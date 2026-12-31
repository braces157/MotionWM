using System;
using System.IO;
using System.Reflection;
using System.Text;
using System.Threading;

static class UpdaterTests
{
    const string AbcHash = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    const string EmptyHash = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    const string OtherHash = "0000000000000000000000000000000000000000000000000000000000000000";
    const string InstallerName = "MotionWM-0.2.3-x64-setup.exe";
    const string InstallerUrl = "https://github.com/braces157/MotionWM/releases/download/v0.2.3/MotionWM-0.2.3-x64-setup.exe";
    const string ChecksumsUrl = "https://github.com/braces157/MotionWM/releases/download/v0.2.3/SHA256SUMS.txt";
    const string ReleaseUrl = "https://github.com/braces157/MotionWM/releases/tag/v0.2.3";

    static int passed;

    static void Check(bool ok, string label)
    {
        if (!ok) throw new Exception(label);
        ++passed;
        Console.WriteLine("PASS " + label);
    }

    static void EqualVersion(Version actual, int major, int minor, int build, string label)
    {
        Check(actual != null && actual.Major == major && actual.Minor == minor && actual.Build == build, label);
    }

    static string Quote(string value)
    {
        if (value == null) return "null";
        return "\"" + value.Replace("\\", "\\\\").Replace("\"", "\\\"") + "\"";
    }

    static string ReleaseJson(string tag, bool draft, bool prerelease, string htmlUrl,
        string installerName, string installerUrl, string checksumsName, string checksumsUrl)
    {
        var text = new StringBuilder();
        text.Append("{");
        text.Append("\"tag_name\":").Append(Quote(tag)).Append(",");
        text.Append("\"draft\":").Append(draft ? "true" : "false").Append(",");
        text.Append("\"prerelease\":").Append(prerelease ? "true" : "false").Append(",");
        text.Append("\"html_url\":").Append(Quote(htmlUrl)).Append(",");
        text.Append("\"assets\":[");
        bool first = true;
        if (installerName != null)
        {
            text.Append("{\"name\":").Append(Quote(installerName))
                .Append(",\"browser_download_url\":").Append(Quote(installerUrl)).Append("}");
            first = false;
        }
        if (checksumsName != null)
        {
            if (!first) text.Append(",");
            text.Append("{\"name\":").Append(Quote(checksumsName))
                .Append(",\"browser_download_url\":").Append(Quote(checksumsUrl)).Append("}");
        }
        text.Append("]}");
        return text.ToString();
    }

    static void VersionTests()
    {
        EqualVersion(AutoUpdater.ParseVersion("v0.2.3"), 0, 2, 3, "parse v-prefixed release tag");
        EqualVersion(AutoUpdater.ParseVersion("0.2.3"), 0, 2, 3, "parse plain version");
        EqualVersion(AutoUpdater.ParseVersion("0.2.3.0"), 0, 2, 3, "normalize four-part version");
        EqualVersion(AutoUpdater.ParseVersion("v1.10.20"), 1, 10, 20, "parse multi-digit version parts");
        EqualVersion(AutoUpdater.ParseVersion("V2.0.1"), 2, 0, 1, "parse uppercase v prefix");

        string[] rejected = {
            null, "", " ", "v", "0.2", "0.2.x", "v0.2.3-beta", "0.2.3+build", "0.2.3-rc1",
            "1.2.3.4.5", "1..3", "abc", "0.2.3 ", " 0.2.3", "1.2.3.4x", "0.2.-3"
        };
        foreach (string raw in rejected)
            Check(AutoUpdater.ParseVersion(raw) == null, "reject invalid version: " + (raw == null ? "<null>" : "\"" + raw + "\""));

        Version current = new Version(0, 2, 3);
        Check(AutoUpdater.IsNewer(current, new Version(0, 2, 4)), "newer patch is newer");
        Check(AutoUpdater.IsNewer(current, new Version(0, 3, 0)), "newer minor is newer");
        Check(AutoUpdater.IsNewer(current, new Version(1, 0, 0)), "newer major is newer");
        Check(AutoUpdater.IsNewer(new Version(1, 2, 3), new Version(1, 10, 0)), "compare version parts numerically");
        Check(!AutoUpdater.IsNewer(current, new Version(0, 2, 3, 5)), "ignore revision when build is equal");
        Check(AutoUpdater.IsNewer(current, new Version(0, 2, 4, 0)), "newer four-part version is newer");
        Check(!AutoUpdater.IsNewer(current, new Version(0, 2, 3)), "equal version is not newer");
        Check(!AutoUpdater.IsNewer(current, new Version(0, 2, 2)), "older patch is not newer");
        Check(!AutoUpdater.IsNewer(current, new Version(0, 1, 99)), "older minor is not newer");
        Check(!AutoUpdater.IsNewer(current, new Version(0, 0, 9)), "older major is not newer");
        Check(!AutoUpdater.IsNewer(new Version(0, 2, 0), new Version(0, 2)), "missing build counts as zero");
        Check(AutoUpdater.IsNewer(new Version(0, 2, 0), new Version(0, 2, 1)), "newer build beats missing build");
        Check(!AutoUpdater.IsNewer(null, current), "missing current version is not newer");
        Check(!AutoUpdater.IsNewer(current, null), "missing candidate version is not newer");
        Check(!AutoUpdater.IsNewer(null, null), "two missing versions are not newer");
    }

    static void UrlTests()
    {
        string[] allowed = {
            AutoUpdater.ReleaseApiUrl,
            "https://github.com/braces157/MotionWM/releases/tag/v0.2.3",
            "https://objects.githubusercontent.com/github-production-release-asset-2e65be/123?sig=abc",
            "https://release-assets.githubusercontent.com/github-production-release-asset/123",
            "https://GITHUB.COM/braces157/MotionWM",
            "https://github.com:443/braces157/MotionWM",
            "https://api.github.com:443/repos/braces157/MotionWM/releases/latest"
        };
        foreach (string url in allowed)
            Check(AutoUpdater.IsAllowedUrl(url), "allow url: " + url);

        string[] rejected = {
            null, "", " ", "not a url", "github.com/braces157/MotionWM",
            "http://github.com/braces157/MotionWM",
            "ftp://github.com/file",
            "javascript:alert(1)",
            "https://evil.com/MotionWM",
            "https://github.com.evil.com/MotionWM",
            "https://evilgithub.com/MotionWM",
            "https://sub.github.com/MotionWM",
            "https://api.github.com.evil.com/repos",
            "https://user@github.com/MotionWM",
            "https://user:pass@github.com/MotionWM",
            "https://github.com@evil.com/MotionWM",
            "https://evil.com@github.com/MotionWM",
            "https://@github.com/MotionWM",
            "https://github.com:bad/MotionWM",
            "https://github.com:8443/braces157/MotionWM",
            "https://api.github.com:80/repos/braces157/MotionWM/releases/latest",
            "https://github.com:80/braces157/MotionWM",
            "https://github.com\\@evil.com/MotionWM",
            " https://github.com/MotionWM",
            "https://github.com/MotionWM ",
            "//github.com/MotionWM",
            "https:///github.com/MotionWM"
        };
        foreach (string url in rejected)
            Check(!AutoUpdater.IsAllowedUrl(url), "reject url: " + (url == null ? "<null>" : "\"" + url + "\""));
    }

    static void ReleaseTests()
    {
        Version current = new Version(0, 2, 2);
        string good = ReleaseJson("v0.2.3", false, false, ReleaseUrl, InstallerName, InstallerUrl, "SHA256SUMS.txt", ChecksumsUrl);
        UpdateInfo info = AutoUpdater.ParseReleaseJson(good, current);
        Check(info != null && info.Version.Equals(new Version(0, 2, 3)) && info.Tag == "v0.2.3"
            && info.ReleaseUrl == ReleaseUrl && info.InstallerUrl == InstallerUrl
            && info.InstallerName == InstallerName && info.ChecksumsUrl == ChecksumsUrl
            && info.HasInstaller,
            "parse a newer release with its installer and checksums");

        Check(AutoUpdater.ParseReleaseJson(good, new Version(0, 2, 3)) == null, "ignore release equal to current version");
        string older = ReleaseJson("v0.2.2", false, false, "https://github.com/braces157/MotionWM/releases/tag/v0.2.2",
            "MotionWM-0.2.2-x64-setup.exe",
            "https://github.com/braces157/MotionWM/releases/download/v0.2.2/MotionWM-0.2.2-x64-setup.exe",
            "SHA256SUMS.txt",
            "https://github.com/braces157/MotionWM/releases/download/v0.2.2/SHA256SUMS.txt");
        Check(AutoUpdater.ParseReleaseJson(older, new Version(0, 2, 3)) == null, "ignore older release");

        Check(AutoUpdater.ParseReleaseJson(ReleaseJson("v0.2.3", true, false, ReleaseUrl, InstallerName, InstallerUrl, "SHA256SUMS.txt", ChecksumsUrl), current) == null,
            "skip draft release");
        Check(AutoUpdater.ParseReleaseJson(ReleaseJson("v0.2.3", false, true, ReleaseUrl, InstallerName, InstallerUrl, "SHA256SUMS.txt", ChecksumsUrl), current) == null,
            "skip prerelease");

        UpdateInfo noChecksums = AutoUpdater.ParseReleaseJson(
            ReleaseJson("v0.2.3", false, false, ReleaseUrl, InstallerName, InstallerUrl, null, null), current);
        Check(noChecksums != null && noChecksums.Version.Equals(new Version(0, 2, 3))
            && noChecksums.ReleaseUrl == ReleaseUrl && noChecksums.InstallerUrl == InstallerUrl
            && noChecksums.ChecksumsUrl == null && !noChecksums.HasInstaller,
            "release without checksums asset still offers the release page");
        UpdateInfo noAssets = AutoUpdater.ParseReleaseJson(
            ReleaseJson("v0.2.3", false, false, ReleaseUrl, null, null, null, null), current);
        Check(noAssets != null && noAssets.Version.Equals(new Version(0, 2, 3))
            && noAssets.ReleaseUrl == ReleaseUrl && noAssets.InstallerUrl == null
            && noAssets.ChecksumsUrl == null && !noAssets.HasInstaller,
            "release without any assets still offers the release page");
        UpdateInfo wrongChecksumsName = AutoUpdater.ParseReleaseJson(
            ReleaseJson("v0.2.3", false, false, ReleaseUrl, InstallerName, InstallerUrl, "SHA256SUMS.txt.sig", ChecksumsUrl), current);
        Check(wrongChecksumsName != null && wrongChecksumsName.InstallerUrl == InstallerUrl
            && wrongChecksumsName.ChecksumsUrl == null && !wrongChecksumsName.HasInstaller,
            "release with wrong checksum asset name falls back to the release page");
        UpdateInfo noInstaller = AutoUpdater.ParseReleaseJson(
            ReleaseJson("v0.2.3", false, false, ReleaseUrl, null, null, "SHA256SUMS.txt", ChecksumsUrl), current);
        Check(noInstaller != null && noInstaller.InstallerUrl == null
            && noInstaller.ChecksumsUrl == ChecksumsUrl && !noInstaller.HasInstaller,
            "release without installer asset falls back to the release page");
        UpdateInfo wrongInstallerName = AutoUpdater.ParseReleaseJson(
            ReleaseJson("v0.2.3", false, false, ReleaseUrl, "MotionWM-0.2.3-x64-setup.exe.sig", InstallerUrl, "SHA256SUMS.txt", ChecksumsUrl), current);
        Check(wrongInstallerName != null && wrongInstallerName.InstallerUrl == null
            && wrongInstallerName.ChecksumsUrl == ChecksumsUrl && !wrongInstallerName.HasInstaller,
            "release with wrong installer asset name falls back to the release page");

        Check(AutoUpdater.ParseReleaseJson(ReleaseJson("v0.2.3", false, false, ReleaseUrl, InstallerName,
            "http://github.com/braces157/MotionWM/releases/download/v0.2.3/MotionWM-0.2.3-x64-setup.exe",
            "SHA256SUMS.txt", ChecksumsUrl), current) == null, "reject insecure installer asset url");
        Check(AutoUpdater.ParseReleaseJson(ReleaseJson("v0.2.3", false, false, ReleaseUrl, InstallerName,
            "https://evil.example/MotionWM-0.2.3-x64-setup.exe",
            "SHA256SUMS.txt", ChecksumsUrl), current) == null, "reject untrusted installer asset url");
        Check(AutoUpdater.ParseReleaseJson(ReleaseJson("v0.2.3", false, false, ReleaseUrl, InstallerName, InstallerUrl,
            "SHA256SUMS.txt", "https://evil.example/SHA256SUMS.txt"), current) == null, "reject untrusted checksums asset url");
        Check(AutoUpdater.ParseReleaseJson(ReleaseJson("v0.2.3", false, false, ReleaseUrl, InstallerName,
            "https://evil.example/MotionWM-0.2.3-x64-setup.exe", null, null), current) == null,
            "reject disallowed installer asset url even without checksums");
        Check(AutoUpdater.ParseReleaseJson(ReleaseJson("v0.2.3", false, false, ReleaseUrl, null, null,
            "SHA256SUMS.txt", "https://evil.example/SHA256SUMS.txt"), current) == null,
            "reject disallowed checksums asset url even without installer");
        Check(AutoUpdater.ParseReleaseJson(ReleaseJson("v0.2.3", false, false, "https://evil.example/release", InstallerName, InstallerUrl,
            "SHA256SUMS.txt", ChecksumsUrl), current) == null, "reject untrusted release url");

        Check(AutoUpdater.ParseReleaseJson(ReleaseJson("v0.2.3-beta", false, false, ReleaseUrl, InstallerName, InstallerUrl, "SHA256SUMS.txt", ChecksumsUrl), current) == null,
            "reject prerelease tag");
        Check(AutoUpdater.ParseReleaseJson(ReleaseJson("not-a-version", false, false, ReleaseUrl, InstallerName, InstallerUrl, "SHA256SUMS.txt", ChecksumsUrl), current) == null,
            "reject invalid tag");
        Check(AutoUpdater.ParseReleaseJson("{ not json", current) == null, "reject malformed json");
        Check(AutoUpdater.ParseReleaseJson("[]", current) == null, "reject non-object json");
        Check(AutoUpdater.ParseReleaseJson(null, current) == null, "reject missing json");
        Check(AutoUpdater.ParseReleaseJson(good, null) == null, "reject missing current version");

        string fourPart = ReleaseJson("v0.2.3.0", false, false, ReleaseUrl, InstallerName, InstallerUrl, "SHA256SUMS.txt", ChecksumsUrl);
        UpdateInfo normalized = AutoUpdater.ParseReleaseJson(fourPart, current);
        Check(normalized != null && normalized.Version.Equals(new Version(0, 2, 3)) && normalized.Tag == "v0.2.3.0",
            "normalize four-part tag and match its three-part installer");
        string fourPartWrongName = ReleaseJson("v0.2.3.0", false, false, ReleaseUrl,
            "MotionWM-0.2.3.0-x64-setup.exe", InstallerUrl, "SHA256SUMS.txt", ChecksumsUrl);
        UpdateInfo wrongNormalizedName = AutoUpdater.ParseReleaseJson(fourPartWrongName, current);
        Check(wrongNormalizedName != null && wrongNormalizedName.InstallerUrl == null
            && !wrongNormalizedName.HasInstaller, "require exact normalized installer name");
    }

    static void ChecksumTests(string root)
    {
        Check(AutoUpdater.ParseExpectedSha256(AbcHash.ToUpperInvariant() + "  " + InstallerName + "\r\n", InstallerName) == AbcHash,
            "parse checksum from CRLF line and lowercase it");
        string lf = OtherHash + "  MotionWM-0.2.2-x64-setup.exe\n\n" + AbcHash + " *" + InstallerName + "\n";
        Check(AutoUpdater.ParseExpectedSha256(lf, InstallerName) == AbcHash, "parse checksum from LF and binary * line");
        string crlf = OtherHash + "  other.exe\r\n" + AbcHash + "  *motionwm-0.2.3-x64-setup.exe\r\n";
        Check(AutoUpdater.ParseExpectedSha256(crlf, InstallerName) == AbcHash, "match checksum filename case-insensitively");
        Check(AutoUpdater.ParseExpectedSha256(AbcHash + "  " + InstallerName + "\n", "MotionWM-0.2.4-x64-setup.exe") == null,
            "return null for wrong filename");
        Check(AutoUpdater.ParseExpectedSha256(AbcHash.Substring(1) + "  " + InstallerName + "\n", InstallerName) == null,
            "reject short checksum");
        Check(AutoUpdater.ParseExpectedSha256(AbcHash + "0  " + InstallerName + "\n", InstallerName) == null,
            "reject long checksum");
        Check(AutoUpdater.ParseExpectedSha256("g" + AbcHash.Substring(1) + "  " + InstallerName + "\n", InstallerName) == null,
            "reject non-hex checksum");
        Check(AutoUpdater.ParseExpectedSha256(null, InstallerName) == null && AutoUpdater.ParseExpectedSha256("", InstallerName) == null,
            "reject empty checksum text");
        Check(AutoUpdater.ParseExpectedSha256(AbcHash + "  " + InstallerName, null) == null, "reject missing checksum filename");
        Check(AutoUpdater.ParseExpectedSha256(AbcHash + "\n", InstallerName) == null, "reject checksum line without filename");

        string file = Path.Combine(root, "payload.bin");
        File.WriteAllBytes(file, Encoding.UTF8.GetBytes("abc"));
        Check(AutoUpdater.VerifyFileSha256(file, AbcHash), "verify matching file sha256");
        Check(AutoUpdater.VerifyFileSha256(file, AbcHash.ToUpperInvariant()), "verify uppercase expected sha256");
        File.WriteAllBytes(file, Encoding.UTF8.GetBytes("abd"));
        Check(!AutoUpdater.VerifyFileSha256(file, AbcHash), "reject file with one tampered byte");
        File.WriteAllBytes(file, new byte[0]);
        Check(AutoUpdater.VerifyFileSha256(file, EmptyHash), "verify empty file sha256");
        Check(!AutoUpdater.VerifyFileSha256(Path.Combine(root, "missing.bin"), AbcHash), "reject missing file for sha256");
        Check(!AutoUpdater.VerifyFileSha256(file, "not-a-checksum"), "reject invalid expected sha256");
        Check(!AutoUpdater.VerifyFileSha256(file, AbcHash.Substring(0, 63)), "reject short expected sha256");
        Check(!AutoUpdater.VerifyFileSha256(file, null), "reject null expected sha256");
        Check(!AutoUpdater.VerifyFileSha256(null, AbcHash), "reject null file path for sha256");
    }

    static void StreamHashTests()
    {
        using (var memory = new MemoryStream(Encoding.UTF8.GetBytes("abc")))
            Check(AutoUpdater.ComputeSha256(memory) == AbcHash, "compute sha256 from stream");
        Check(AutoUpdater.ComputeSha256(null) == null, "compute sha256 of null stream");
        using (var memory = new MemoryStream(Encoding.UTF8.GetBytes("abc")))
            Check(AutoUpdater.VerifyStreamSha256(memory, AbcHash), "verify matching stream sha256");
        using (var memory = new MemoryStream(Encoding.UTF8.GetBytes("abc")))
            Check(AutoUpdater.VerifyStreamSha256(memory, AbcHash.ToUpperInvariant()), "verify uppercase expected stream sha256");
        using (var memory = new MemoryStream(Encoding.UTF8.GetBytes("abd")))
            Check(!AutoUpdater.VerifyStreamSha256(memory, AbcHash), "reject mismatched stream sha256");
        using (var memory = new MemoryStream(new byte[0]))
            Check(AutoUpdater.VerifyStreamSha256(memory, EmptyHash), "verify empty stream sha256");
        Check(!AutoUpdater.VerifyStreamSha256(null, AbcHash), "reject null stream for sha256");
        using (var memory = new MemoryStream(Encoding.UTF8.GetBytes("abc")))
            Check(!AutoUpdater.VerifyStreamSha256(memory, "not-a-checksum"), "reject invalid expected stream sha256");
    }

    static void VerifiedInstallerTests(string root)
    {
        string dir = Path.Combine(root, "verified-installer");
        Directory.CreateDirectory(dir);
        string exe = Path.Combine(dir, InstallerName);
        File.WriteAllBytes(exe, Encoding.UTF8.GetBytes("abc"));

        var lockStream = new FileStream(exe, FileMode.Open, FileAccess.Read, FileShare.Read);
        var verified = new VerifiedInstaller(exe, dir, lockStream);
        Check(verified.ExePath == exe && verified.TempDirectory == dir, "verified installer exposes its paths");

        bool writeBlocked = false;
        try
        {
            using (var write = new FileStream(exe, FileMode.Open, FileAccess.Write, FileShare.ReadWrite)) { }
        }
        catch (IOException) { writeBlocked = true; }
        Check(writeBlocked, "verified installer holds a deny-write lock");

        bool deleteBlocked = false;
        try { File.Delete(exe); }
        catch (IOException) { deleteBlocked = true; }
        catch (UnauthorizedAccessException) { deleteBlocked = true; }
        Check(deleteBlocked, "verified installer holds a deny-delete lock");

        verified.ReleaseLock();
        bool writable = false;
        try
        {
            using (var write = new FileStream(exe, FileMode.Open, FileAccess.Write, FileShare.ReadWrite))
            {
                writable = true;
            }
        }
        catch (IOException) { writable = false; }
        Check(writable, "lock releases after ReleaseLock");
        verified.ReleaseLock();
        verified.Dispose();
        Check(AutoUpdater.VerifyFileSha256(exe, AbcHash), "installer file remains intact after lock release");

        var secondLock = new FileStream(exe, FileMode.Open, FileAccess.Read, FileShare.Read);
        var second = new VerifiedInstaller(exe, dir, secondLock);
        second.DeleteArtifacts();
        Check(!Directory.Exists(dir), "DeleteArtifacts removes the temp directory");
        second.DeleteArtifacts();
        second.Dispose();

        string launchDir = Path.Combine(root, "failed-launch");
        Directory.CreateDirectory(launchDir);
        string dummy = Path.Combine(launchDir, "dummy.exe");
        File.WriteAllBytes(dummy, Encoding.UTF8.GetBytes("abc"));
        var launchLock = new FileStream(dummy, FileMode.Open, FileAccess.Read, FileShare.Read);
        var launchInstaller = new VerifiedInstaller(Path.Combine(launchDir, "missing.exe"), launchDir, launchLock);
        bool launchFailed = false;
        try { AutoUpdater.LaunchInstaller(launchInstaller); }
        catch (Exception) { launchFailed = true; }
        Check(launchFailed && !Directory.Exists(launchDir),
            "failed installer launch releases lock and deletes artifacts");
    }

    static string ConfigFile(string root, string name, string text)
    {
        string path = Path.Combine(root, name);
        File.WriteAllText(path, text, new UTF8Encoding(false));
        return path;
    }

    static void ConfigTests(string root)
    {
        Check(AutoUpdater.ReadCheckOnStartup(Path.Combine(root, "missing.toml")), "missing config defaults to true");
        Check(AutoUpdater.ReadCheckOnStartup(null) && AutoUpdater.ReadCheckOnStartup(""), "empty config path defaults to true");
        Check(AutoUpdater.ReadCheckOnStartup(root), "directory config path defaults to true");

        string path = ConfigFile(root, "no-section.toml", "[layout]\nstyle = \"niri\"\n");
        Check(AutoUpdater.ReadCheckOnStartup(path), "config without updates section defaults to true");

        path = ConfigFile(root, "disabled.toml", "[updates]\ncheck_on_startup = false\n");
        Check(!AutoUpdater.ReadCheckOnStartup(path), "read check_on_startup = false");

        path = ConfigFile(root, "enabled.toml", "[updates]\ncheck_on_startup = true\n");
        Check(AutoUpdater.ReadCheckOnStartup(path), "read check_on_startup = true");

        path = ConfigFile(root, "default-key.toml", "[updates]\nother = 1\n");
        Check(AutoUpdater.ReadCheckOnStartup(path), "updates section without key defaults to true");

        path = ConfigFile(root, "comments.toml", "# [updates]\n# check_on_startup = false\n[layout]\nstyle = \"niri\" # comment\n");
        Check(AutoUpdater.ReadCheckOnStartup(path), "ignore commented section and key");

        path = ConfigFile(root, "inline-comments.toml", "[updates] # section comment\ncheck_on_startup = false # disabled\n");
        Check(!AutoUpdater.ReadCheckOnStartup(path), "strip inline comments outside quotes");

        path = ConfigFile(root, "quoted-hash.toml", "[updates]\nnote = \"a # b\"\ncheck_on_startup = false\n");
        Check(!AutoUpdater.ReadCheckOnStartup(path), "keep hash inside double-quoted value");
        path = ConfigFile(root, "quoted-hash-single.toml", "[updates]\nnote = 'a # b'\ncheck_on_startup = false\n");
        Check(!AutoUpdater.ReadCheckOnStartup(path), "keep hash inside single-quoted value");

        path = ConfigFile(root, "other-section.toml", "[other]\ncheck_on_startup = false\n");
        Check(AutoUpdater.ReadCheckOnStartup(path), "ignore key in another section");
        path = ConfigFile(root, "after-section.toml", "[updates]\n[other]\ncheck_on_startup = false\n");
        Check(AutoUpdater.ReadCheckOnStartup(path), "ignore key after leaving updates section");
        path = ConfigFile(root, "stay-false.toml", "[updates]\ncheck_on_startup = false\n[other]\ncheck_on_startup = true\n");
        Check(!AutoUpdater.ReadCheckOnStartup(path), "keep updates value when another section follows");
        path = ConfigFile(root, "leave-false.toml", "[updates]\ncheck_on_startup = false\n[layout]\ncheck_on_startup = true\n");
        Check(!AutoUpdater.ReadCheckOnStartup(path), "ignore later key in a non-updates section");

        path = ConfigFile(root, "case-space.toml", "[updates]\n  CHECK_ON_STARTUP   =   FALSE  \n");
        Check(!AutoUpdater.ReadCheckOnStartup(path), "read key and value case-insensitively with whitespace");
        path = ConfigFile(root, "no-spaces.toml", "[updates]\ncheck_on_startup=false\n");
        Check(!AutoUpdater.ReadCheckOnStartup(path), "read key and value without spaces");
        path = ConfigFile(root, "spaced-section.toml", "[ updates ]\ncheck_on_startup = false\n");
        Check(!AutoUpdater.ReadCheckOnStartup(path), "read updates section with inner whitespace");
        path = ConfigFile(root, "quoted-key.toml", "[updates]\n\"check_on_startup\" = false\n");
        Check(!AutoUpdater.ReadCheckOnStartup(path), "read quoted check_on_startup key");
        path = ConfigFile(root, "quoted-section.toml", "[\"updates\"]\ncheck_on_startup = false\n");
        Check(!AutoUpdater.ReadCheckOnStartup(path), "read quoted updates section");
        path = ConfigFile(root, "crlf-config.toml", "[updates]\r\ncheck_on_startup = false\r\n");
        Check(!AutoUpdater.ReadCheckOnStartup(path), "read CRLF config file");

        path = ConfigFile(root, "dotted-false.toml", "updates.check_on_startup = false\n[layout]\nsmart_gaps = true\n");
        Check(!AutoUpdater.ReadCheckOnStartup(path), "read top-level dotted updates.check_on_startup = false");
        path = ConfigFile(root, "dotted-true.toml", "updates.check_on_startup = true\n");
        Check(AutoUpdater.ReadCheckOnStartup(path), "read top-level dotted updates.check_on_startup = true");
        path = ConfigFile(root, "dotted-quoted.toml", "\"updates\".'check_on_startup' = false # off\n");
        Check(!AutoUpdater.ReadCheckOnStartup(path), "read quoted top-level dotted updates key with comment");
        path = ConfigFile(root, "dotted-in-section.toml", "[layout]\nupdates.check_on_startup = false\n");
        Check(AutoUpdater.ReadCheckOnStartup(path), "ignore dotted updates key inside another section");
        path = ConfigFile(root, "inline-false.toml", "updates = { check_on_startup = false }\n");
        Check(!AutoUpdater.ReadCheckOnStartup(path), "read top-level inline table updates = { check_on_startup = false }");
        path = ConfigFile(root, "inline-multi.toml", "updates = { note = \"a,b=c\", \"check_on_startup\" = false }\n");
        Check(!AutoUpdater.ReadCheckOnStartup(path), "read inline table with quoted comma and quoted key");
        path = ConfigFile(root, "inline-true.toml", "updates = { check_on_startup = true }\n");
        Check(AutoUpdater.ReadCheckOnStartup(path), "read top-level inline table updates = { check_on_startup = true }");
        path = ConfigFile(root, "inline-in-section.toml", "[layout]\nupdates = { check_on_startup = false }\n");
        Check(AutoUpdater.ReadCheckOnStartup(path), "ignore inline updates table inside another section");

        Check(AutoUpdater.ReadAutoInstall(Path.Combine(root, "missing.toml")), "missing config defaults auto_install to true");
        Check(AutoUpdater.ReadAutoInstall(null) && AutoUpdater.ReadAutoInstall(""), "empty config path defaults auto_install to true");
        path = ConfigFile(root, "auto-install-false.toml", "[updates]\ncheck_on_startup = true\nauto_install = false\n");
        Check(!AutoUpdater.ReadAutoInstall(path) && AutoUpdater.ReadCheckOnStartup(path), "read auto_install = false without affecting check_on_startup");
        path = ConfigFile(root, "auto-install-true.toml", "[updates]\nauto_install = true\n");
        Check(AutoUpdater.ReadAutoInstall(path), "read auto_install = true");
        path = ConfigFile(root, "auto-install-dotted.toml", "updates.auto_install = false\n");
        Check(!AutoUpdater.ReadAutoInstall(path), "read top-level dotted updates.auto_install = false");
        path = ConfigFile(root, "auto-install-inline.toml", "updates = { check_on_startup = true, auto_install = false }\n");
        Check(!AutoUpdater.ReadAutoInstall(path), "read inline table updates.auto_install = false");
        path = ConfigFile(root, "auto-install-other-section.toml", "[app]\nauto_install = false\n");
        Check(AutoUpdater.ReadAutoInstall(path), "ignore auto_install in another section");
        path = ConfigFile(root, "auto-install-escaped.toml", "[updates]\n\"\\u0061uto_install\" = false\n");
        Check(!AutoUpdater.ReadAutoInstall(path), "decode escaped TOML basic-string key for auto_install");
        path = ConfigFile(root, "auto-install-escaped-dotted.toml", "\"\\u0075pdates\".\"auto_\\u0069nstall\" = false\n");
        Check(!AutoUpdater.ReadAutoInstall(path), "decode escaped TOML dotted key for auto_install");
        path = ConfigFile(root, "auto-install-escaped-inline.toml", "updates = { \"auto_\\u0069nstall\" = false }\n");
        Check(!AutoUpdater.ReadAutoInstall(path), "decode escaped TOML inline-table key for auto_install");
        path = ConfigFile(root, "auto-install-multiline-basic.toml", "note = \"\"\"\n[updates]\nauto_install = false\ncheck_on_startup = false\n\"\"\"\n");
        Check(AutoUpdater.ReadAutoInstall(path) && AutoUpdater.ReadCheckOnStartup(path),
            "ignore fake updates section and keys inside multiline basic string");
        path = ConfigFile(root, "auto-install-multiline-literal.toml", "note = '''\n[updates]\nauto_install = false\n'''\n[updates]\nauto_install = true\n");
        Check(AutoUpdater.ReadAutoInstall(path),
            "ignore fake updates section inside multiline literal string");
        path = ConfigFile(root, "auto-install-after-multiline.toml", "note = \"\"\"\n[updates]\nauto_install = true\n\"\"\"\n[updates]\nauto_install = false\n");
        Check(!AutoUpdater.ReadAutoInstall(path),
            "read real auto_install = false following a multiline string");
    }

    static void InstallCopyTests(string root)
    {
        string installed = Path.Combine(root, "installed");
        string portable = Path.Combine(root, "portable");
        Directory.CreateDirectory(installed);
        Directory.CreateDirectory(portable);
        Check(!AutoUpdater.IsInstalledCopy(installed), "directory without uninstaller is not an installed copy");
        File.WriteAllText(Path.Combine(installed, "unins000.exe"), "");
        Check(AutoUpdater.IsInstalledCopy(installed), "directory with uninstaller is an installed copy");
        Check(!AutoUpdater.IsInstalledCopy(portable), "empty directory is not an installed copy");
        Check(!AutoUpdater.IsInstalledCopy(null), "null directory is not an installed copy");
        Check(!AutoUpdater.IsInstalledCopy(""), "empty directory is not an installed copy");
        Check(!AutoUpdater.IsInstalledCopy(Path.Combine(root, "missing-dir")), "missing directory is not an installed copy");
    }

    static void CleanupTests(string root)
    {
        string cleanupRoot = Path.Combine(root, "cleanup");
        Directory.CreateDirectory(cleanupRoot);
        DateTime now = new DateTime(2026, 1, 2, 3, 4, 5, DateTimeKind.Utc);

        string oldDir = Path.Combine(cleanupRoot, "MotionWM-Update-0.2.3-old");
        Directory.CreateDirectory(oldDir);
        File.WriteAllText(Path.Combine(oldDir, "MotionWM-0.2.3-x64-setup.exe"), "old");
        Directory.SetLastWriteTimeUtc(oldDir, now.AddHours(-2));

        string oldEmpty = Path.Combine(cleanupRoot, "MotionWM-Update-0.2.4-empty");
        Directory.CreateDirectory(oldEmpty);
        Directory.SetLastWriteTimeUtc(oldEmpty, now.AddHours(-25));

        string fresh = Path.Combine(cleanupRoot, "MotionWM-Update-0.2.3-fresh");
        Directory.CreateDirectory(fresh);
        File.WriteAllText(Path.Combine(fresh, "MotionWM-0.2.3-x64-setup.exe"), "fresh");
        Directory.SetLastWriteTimeUtc(fresh, now.AddMinutes(-30));

        string unrelatedOld = Path.Combine(cleanupRoot, "Other-Update-0.2.3-old");
        Directory.CreateDirectory(unrelatedOld);
        Directory.SetLastWriteTimeUtc(unrelatedOld, now.AddHours(-2));

        string unrelatedName = Path.Combine(cleanupRoot, "MotionWM-0.2.3");
        Directory.CreateDirectory(unrelatedName);
        Directory.SetLastWriteTimeUtc(unrelatedName, now.AddHours(-2));

        AutoUpdater.CleanupOldDownloadsIn(cleanupRoot, now);

        Check(!Directory.Exists(oldDir), "delete old update download directory and contents");
        Check(!Directory.Exists(oldEmpty), "delete old empty update download directory");
        Check(Directory.Exists(fresh), "keep fresh update download directory");
        Check(Directory.Exists(unrelatedOld), "keep unrelated old directory");
        Check(Directory.Exists(unrelatedName), "keep old directory with non-update name");

        bool threw = false;
        try
        {
            AutoUpdater.CleanupOldDownloadsIn(null, now);
            AutoUpdater.CleanupOldDownloadsIn("", now);
            AutoUpdater.CleanupOldDownloadsIn(Path.Combine(root, "missing-cleanup-root"), now);
        }
        catch (Exception) { threw = true; }
        Check(!threw, "cleanup tolerates null, empty, and missing roots");
    }

    static void CanAutoInstallTests(string root)
    {
        string userLocal = Path.Combine(root, "UserA", "AppData", "Local");
        string otherLocal = Path.Combine(root, "UserB", "AppData", "Local");
        string siblingPrefixLocal = Path.Combine(root, "UserA", "AppData", "LocalOther");
        string installed = Path.Combine(userLocal, "Programs", "MotionWM");
        string siblingPrefixInstall = Path.Combine(siblingPrefixLocal, "Programs", "MotionWM");
        string portable = Path.Combine(userLocal, "portable");
        Directory.CreateDirectory(installed);
        Directory.CreateDirectory(siblingPrefixInstall);
        Directory.CreateDirectory(portable);
        File.WriteAllText(Path.Combine(installed, "unins000.exe"), "");
        File.WriteAllText(Path.Combine(siblingPrefixInstall, "unins000.exe"), "");

        UpdateInfo withInstaller = new UpdateInfo();
        withInstaller.Version = new Version(0, 2, 3);
        withInstaller.Tag = "v0.2.3";
        withInstaller.InstallerName = InstallerName;
        withInstaller.InstallerUrl = InstallerUrl;
        withInstaller.ChecksumsUrl = ChecksumsUrl;

        UpdateInfo noInstaller = new UpdateInfo();
        noInstaller.Version = new Version(0, 2, 3);
        noInstaller.Tag = "v0.2.3";
        noInstaller.InstallerName = InstallerName;
        noInstaller.InstallerUrl = InstallerUrl;

        Check(withInstaller.HasInstaller, "update info with both assets has an installer");
        Check(!noInstaller.HasInstaller, "update info without checksums has no installer");
        Check(!AutoUpdater.CanAutoInstall(installed, noInstaller), "cannot auto-install without installer assets");
        Check(!AutoUpdater.CanAutoInstall(portable, withInstaller), "cannot auto-install portable copy");
        Check(!AutoUpdater.CanAutoInstall(null, withInstaller), "cannot auto-install null startup dir");
        Check(!AutoUpdater.CanAutoInstall("", withInstaller), "cannot auto-install empty startup dir");
        Check(!AutoUpdater.CanAutoInstall(installed, null), "cannot auto-install missing update info");
        Check(AutoUpdater.CanAutoInstall(installed, withInstaller, false, userLocal),
            "unelevated installed copy can auto-install");
        Check(AutoUpdater.CanAutoInstall(installed, withInstaller, true, userLocal),
            "elevated installed copy under same user LocalAppData can auto-install");
        Check(!AutoUpdater.CanAutoInstall(installed, withInstaller, true, otherLocal),
            "elevated copy under a different user LocalAppData cannot auto-install");
        Check(!AutoUpdater.CanAutoInstall(siblingPrefixInstall, withInstaller, true, userLocal),
            "elevated prefix-collision directory cannot auto-install");
        Check(!AutoUpdater.CanAutoInstall(installed, withInstaller, true, null),
            "elevated copy with missing LocalAppData cannot auto-install");
        Check(!AutoUpdater.CanAutoInstall(installed, withInstaller, true, ""),
            "elevated copy with empty LocalAppData cannot auto-install");
        bool underCurrentLocal = AutoUpdater.IsUnderDirectory(
            installed, Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData));
        Check(AutoUpdater.CanAutoInstall(installed, withInstaller) == (!AutoUpdater.IsElevated() || underCurrentLocal),
            "default CanAutoInstall allows installed copy unless elevated outside current user LocalAppData");

        string testMutexName = @"Local\MotionWM_UpdaterTest_" + Guid.NewGuid().ToString("N");
        Check(!AutoUpdater.IsNamedMutexHeld(null) && !AutoUpdater.IsNamedMutexHeld(""),
            "IsNamedMutexHeld returns false for empty name");
        Check(!AutoUpdater.IsNamedMutexHeld(testMutexName),
            "IsNamedMutexHeld returns false when mutex does not exist");
        bool created;
        using (new Mutex(true, testMutexName, out created))
        {
            Check(created && AutoUpdater.IsNamedMutexHeld(testMutexName),
                "IsNamedMutexHeld returns true while Settings mutex is held");
        }
        Check(!AutoUpdater.IsNamedMutexHeld(testMutexName),
            "IsNamedMutexHeld returns false after mutex is released");
    }

    static void ApiAndAsyncTests()
    {
        Check(AutoUpdater.ReleaseApiUrl == "https://api.github.com/repos/braces157/MotionWM/releases/latest", "release api url");
        Version current = AutoUpdater.CurrentVersion();
        Version assembly = Assembly.GetExecutingAssembly().GetName().Version;
        Check(current != null && current.Major == assembly.Major && current.Minor == assembly.Minor
            && current.Build == (assembly.Build < 0 ? 0 : assembly.Build) && current.Revision == -1,
            "current version is normalized to three components");

        UpdateCheckResult nullResult = AutoUpdater.CheckAsync(null, CancellationToken.None).GetAwaiter().GetResult();
        Check(nullResult != null && nullResult.Status == UpdateCheckStatus.Error
            && !String.IsNullOrEmpty(nullResult.ErrorMessage) && nullResult.Update == null,
            "check with unknown version reports a clean error");

        using (var cts = new CancellationTokenSource())
        {
            cts.Cancel();
            UpdateCheckResult cancelled = AutoUpdater.CheckAsync(new Version(0, 2, 3), cts.Token).GetAwaiter().GetResult();
            Check(cancelled != null && cancelled.Status == UpdateCheckStatus.Error
                && !String.IsNullOrEmpty(cancelled.ErrorMessage),
                "cancelled update check reports an error instead of throwing");
        }

        bool threw = false;
        try { AutoUpdater.DownloadAndVerifyInstallerAsync(null, CancellationToken.None).GetAwaiter().GetResult(); }
        catch (Exception) { threw = true; }
        Check(threw, "download rejects missing update information");

        UpdateInfo badChecksums = new UpdateInfo();
        badChecksums.Version = new Version(0, 2, 3);
        badChecksums.InstallerName = InstallerName;
        badChecksums.ChecksumsUrl = "http://github.com/braces157/MotionWM/releases/download/v0.2.3/SHA256SUMS.txt";
        badChecksums.InstallerUrl = InstallerUrl;
        threw = false;
        try { AutoUpdater.DownloadAndVerifyInstallerAsync(badChecksums, CancellationToken.None).GetAwaiter().GetResult(); }
        catch (Exception) { threw = true; }
        Check(threw, "download rejects disallowed checksums url");

        UpdateInfo badInstaller = new UpdateInfo();
        badInstaller.Version = new Version(0, 2, 3);
        badInstaller.InstallerName = InstallerName;
        badInstaller.ChecksumsUrl = ChecksumsUrl;
        badInstaller.InstallerUrl = "https://evil.example/MotionWM-0.2.3-x64-setup.exe";
        threw = false;
        try { AutoUpdater.DownloadAndVerifyInstallerAsync(badInstaller, CancellationToken.None).GetAwaiter().GetResult(); }
        catch (Exception) { threw = true; }
        Check(threw, "download rejects disallowed installer url");

        UpdateInfo badName = new UpdateInfo();
        badName.Version = new Version(0, 2, 3);
        badName.InstallerName = "..\\evil.exe";
        badName.ChecksumsUrl = ChecksumsUrl;
        badName.InstallerUrl = InstallerUrl;
        threw = false;
        try { AutoUpdater.DownloadAndVerifyInstallerAsync(badName, CancellationToken.None).GetAwaiter().GetResult(); }
        catch (Exception) { threw = true; }
        Check(threw, "download rejects unsafe installer name");

        UpdateInfo noInstallerAssets = new UpdateInfo();
        noInstallerAssets.Version = new Version(0, 2, 3);
        noInstallerAssets.InstallerName = InstallerName;
        threw = false;
        try { AutoUpdater.DownloadAndVerifyInstallerAsync(noInstallerAssets, CancellationToken.None).GetAwaiter().GetResult(); }
        catch (Exception) { threw = true; }
        Check(threw, "download rejects update without installer assets");

        UpdateInfo partialInstaller = new UpdateInfo();
        partialInstaller.Version = new Version(0, 2, 3);
        partialInstaller.InstallerName = InstallerName;
        partialInstaller.InstallerUrl = InstallerUrl;
        threw = false;
        try { AutoUpdater.DownloadAndVerifyInstallerAsync(partialInstaller, CancellationToken.None).GetAwaiter().GetResult(); }
        catch (Exception) { threw = true; }
        Check(threw, "download rejects update without checksums url");

        UpdateInfo valid = new UpdateInfo();
        valid.Version = new Version(0, 2, 3);
        valid.InstallerName = InstallerName;
        valid.ChecksumsUrl = ChecksumsUrl;
        valid.InstallerUrl = InstallerUrl;
        using (var cts = new CancellationTokenSource())
        {
            cts.Cancel();
            threw = false;
            try { AutoUpdater.DownloadAndVerifyInstallerAsync(valid, cts.Token).GetAwaiter().GetResult(); }
            catch (OperationCanceledException) { threw = true; }
            Check(threw, "download cancels before touching the network");
        }

        bool launchThrew = false;
        try { AutoUpdater.LaunchInstaller(null); }
        catch (Exception) { launchThrew = true; }
        Check(launchThrew, "launch rejects missing installer path");
    }

    public static void Main(string[] args)
    {
        string root = Path.Combine(Path.GetTempPath(), "MotionWM-UpdaterTests-" + Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(root);
        try
        {
            VersionTests();
            UrlTests();
            ReleaseTests();
            ChecksumTests(root);
            StreamHashTests();
            VerifiedInstallerTests(root);
            ConfigTests(root);
            InstallCopyTests(root);
            CanAutoInstallTests(root);
            CleanupTests(root);
            ApiAndAsyncTests();
            Console.WriteLine("All " + passed + " updater checks passed.");
        }
        finally
        {
            try { if (Directory.Exists(root)) Directory.Delete(root, true); }
            catch (Exception) { }
        }
    }
}
