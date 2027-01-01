using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Reflection;
using System.Text;
using System.Threading;

static class AppLifecycleTests
{
    static int passed;

    static void Check(bool ok, string label)
    {
        if (!ok) throw new Exception(label);
        ++passed;
        Console.WriteLine("PASS " + label);
    }

    static string ConfigFile(string root, string name, string text)
    {
        string path = Path.Combine(root, name);
        File.WriteAllText(path, text, new UTF8Encoding(false));
        return path;
    }

    static void ReadTests(string root)
    {
        Check(AppLifecycle.StartSignal == @"Local\MotionWMTray.Start", "start signal constant");
        Check(AppLifecycle.ExitSignal == @"Local\MotionWMTray.Exit", "exit signal constant");
        Check(AppLifecycle.ReloadSignal == @"Local\MotionWMTray.Reload", "reload signal constant");
        Check(AppLifecycle.TrayManagedTaskSource == "MotionWMTray", "tray managed startup task source constant");
        Check(!AppLifecycle.IsTrayManagedStartupTask(null), "IsTrayManagedStartupTask(null) returns false");
        Check(!AppLifecycle.IsTrayManagedStartupTask(""), "IsTrayManagedStartupTask(empty) returns false");
        Check(!AppLifecycle.IsTrayManagedStartupTask("MotionWM - NonExistent-" + Guid.NewGuid().ToString("N")),
            "IsTrayManagedStartupTask returns false for missing task");
        Check(AppLifecycle.ExitCodeAccessDenied == 2, "exit code access denied constant");
        Check(AppLifecycle.ExitCodeAccountMismatch == 3, "exit code account mismatch constant");
        Check(AppLifecycle.ExitCodeCancelled == 4, "exit code cancelled constant");

        Check(!AppLifecycle.ReadAlwaysRunAsAdmin(Path.Combine(root, "missing.toml")), "missing file defaults to false");
        Check(!AppLifecycle.ReadAlwaysRunAsAdmin(null) && !AppLifecycle.ReadAlwaysRunAsAdmin(""), "empty path defaults to false");
        Check(!AppLifecycle.ReadAlwaysRunAsAdmin(root), "directory path defaults to false");

        Check(!AppLifecycle.ReadAlwaysRunAsAdminText(null), "null text defaults to false");
        Check(!AppLifecycle.ReadAlwaysRunAsAdminText(""), "empty text defaults to false");
        Check(!AppLifecycle.ReadAlwaysRunAsAdminText("[layout]\nstyle = \"niri\"\n"), "missing app section defaults to false");
        Check(!AppLifecycle.ReadAlwaysRunAsAdminText("[app]\nother = 1\n"), "app section without key defaults to false");

        Check(AppLifecycle.ReadAlwaysRunAsAdminText("[app]\nalways_run_as_admin = true\n"), "read [app] true");
        Check(!AppLifecycle.ReadAlwaysRunAsAdminText("[app]\nalways_run_as_admin = false\n"), "read [app] false");
        Check(AppLifecycle.ReadAlwaysRunAsAdminText("[ app ]\n  ALWAYS_RUN_AS_ADMIN  =  TRUE  \n"), "read spaced/case-insensitive [app]");
        Check(AppLifecycle.ReadAlwaysRunAsAdminText("[app]\nalways_run_as_admin=true\n"), "read without spaces around =");
        Check(AppLifecycle.ReadAlwaysRunAsAdminText("[\"app\"]\n\"always_run_as_admin\" = true\n"), "read double-quoted section and key");
        Check(AppLifecycle.ReadAlwaysRunAsAdminText("['app']\n'always_run_as_admin' = true\n"), "read single-quoted section and key");
        Check(AppLifecycle.ReadAlwaysRunAsAdminText("[app] # comment\nalways_run_as_admin = true # enabled\n"), "read with inline comments");
        Check(AppLifecycle.ReadAlwaysRunAsAdminText("[app]\nnote = \"a # b\"\nalways_run_as_admin = true\n"), "preserve hash in double quotes");
        Check(AppLifecycle.ReadAlwaysRunAsAdminText("[app]\nnote = 'a # b'\nalways_run_as_admin = true\n"), "preserve hash in single quotes");
        Check(AppLifecycle.ReadAlwaysRunAsAdminText("[app]\r\nalways_run_as_admin = true\r\n"), "read CRLF");
        Check(AppLifecycle.ReadAlwaysRunAsAdminText("\uFEFF[app]\nalways_run_as_admin = true\n"), "read UTF-8 BOM text");

        Check(!AppLifecycle.ReadAlwaysRunAsAdminText("# [app]\n# always_run_as_admin = true\n"), "ignore commented section and key");
        Check(!AppLifecycle.ReadAlwaysRunAsAdminText("[updates]\nalways_run_as_admin = true\n"), "ignore key in [updates]");
        Check(!AppLifecycle.ReadAlwaysRunAsAdminText("[layout]\nalways_run_as_admin = true\n"), "ignore key in [layout]");
        Check(!AppLifecycle.ReadAlwaysRunAsAdminText("[[app]]\nalways_run_as_admin = true\n"), "ignore array-of-tables [[app]]");
        Check(AppLifecycle.ReadAlwaysRunAsAdminText("[app]\nalways_run_as_admin = true\n[other]\nalways_run_as_admin = false\n"), "keep [app] value when another section follows");
        Check(!AppLifecycle.ReadAlwaysRunAsAdminText("[app]\n[other]\nalways_run_as_admin = true\n"), "ignore key after leaving [app]");

        Check(AppLifecycle.ReadAlwaysRunAsAdminText("app.always_run_as_admin = true\n[layout]\nsmart_gaps = true\n"), "read top-level dotted true");
        Check(!AppLifecycle.ReadAlwaysRunAsAdminText("app.always_run_as_admin = false\n"), "read top-level dotted false");
        Check(AppLifecycle.ReadAlwaysRunAsAdminText("\"app\".'always_run_as_admin' = true # on\n"), "read quoted top-level dotted with comment");
        Check(!AppLifecycle.ReadAlwaysRunAsAdminText("[layout]\napp.always_run_as_admin = true\n"), "ignore dotted key in other section");

        Check(AppLifecycle.ReadAlwaysRunAsAdminText("app = { always_run_as_admin = true }\n"), "read inline table true");
        Check(!AppLifecycle.ReadAlwaysRunAsAdminText("app = { always_run_as_admin = false }\n"), "read inline table false");
        Check(AppLifecycle.ReadAlwaysRunAsAdminText("app = { note = \"a,b=c\", \"always_run_as_admin\" = true }\n"), "read inline table with quoted comma");
        Check(!AppLifecycle.ReadAlwaysRunAsAdminText("[layout]\napp = { always_run_as_admin = true }\n"), "ignore inline table in other section");

        string trueFile = ConfigFile(root, "true.toml", "[app]\nalways_run_as_admin = true\n");
        string falseFile = ConfigFile(root, "false.toml", "[app]\nalways_run_as_admin = false\n");
        Check(AppLifecycle.ReadAlwaysRunAsAdmin(trueFile), "read true from file");
        Check(!AppLifecycle.ReadAlwaysRunAsAdmin(falseFile), "read false from file");
    }

    static void SetTextTests()
    {
        string fromEmpty = AppLifecycle.SetAlwaysRunAsAdminText("", true);
        Check(fromEmpty == "[app]\nalways_run_as_admin = true\n", "empty text creates [app] with LF");
        Check(AppLifecycle.ReadAlwaysRunAsAdminText(fromEmpty), "empty text set true reads true");

        string fromNull = AppLifecycle.SetAlwaysRunAsAdminText(null, false);
        Check(fromNull == "[app]\nalways_run_as_admin = false\n", "null text creates [app] false");
        Check(!AppLifecycle.ReadAlwaysRunAsAdminText(fromNull), "null text set false reads false");

        string existingWithComment = "[layout]\nstyle = \"niri\"\n\n[app]\n  always_run_as_admin = false # keep this\nother = \"x # y\"\n";
        string updatedComment = AppLifecycle.SetAlwaysRunAsAdminText(existingWithComment, true);
        Check(updatedComment == "[layout]\nstyle = \"niri\"\n\n[app]\n  always_run_as_admin = true # keep this\nother = \"x # y\"\n",
            "case A preserves indentation and inline comment");
        Check(AppLifecycle.ReadAlwaysRunAsAdminText(updatedComment), "case A reads true");

        string existingNoKey = "[app] # header\nother = 1\n[layout]\nstyle = \"niri\"\n";
        string inserted = AppLifecycle.SetAlwaysRunAsAdminText(existingNoKey, true);
        Check(inserted == "[app] # header\nalways_run_as_admin = true\nother = 1\n[layout]\nstyle = \"niri\"\n",
            "case B inserts immediately after [app] header");
        Check(AppLifecycle.ReadAlwaysRunAsAdminText(inserted), "case B reads true");

        string headerOnlyNoNewline = "[app]";
        string headerOnlyUpdated = AppLifecycle.SetAlwaysRunAsAdminText(headerOnlyNoNewline, true);
        Check(headerOnlyUpdated == "[app]\nalways_run_as_admin = true\n", "case B handles [app] without trailing newline");
        Check(AppLifecycle.ReadAlwaysRunAsAdminText(headerOnlyUpdated), "case B header-only reads true");

        string dotted = "app.always_run_as_admin = false # dotted\n[layout]\nsmart_gaps = true\n";
        string dottedTrue = AppLifecycle.SetAlwaysRunAsAdminText(dotted, true);
        Check(dottedTrue == "app.always_run_as_admin = true # dotted\n[layout]\nsmart_gaps = true\n",
            "case C updates dotted key in place with comment preserved");
        Check(AppLifecycle.ReadAlwaysRunAsAdminText(dottedTrue), "case C reads true");

        string inlineExisting = "app = { note = \"a,b=c\", always_run_as_admin = false } # inline\n";
        string inlineTrue = AppLifecycle.SetAlwaysRunAsAdminText(inlineExisting, true);
        Check(inlineTrue == "app = { note = \"a,b=c\", always_run_as_admin = true } # inline\n",
            "case D updates existing key in inline table");
        Check(AppLifecycle.ReadAlwaysRunAsAdminText(inlineTrue), "case D existing reads true");

        string inlineMissing = "app = { foo = \"bar\" } # inline\n";
        string inlineInserted = AppLifecycle.SetAlwaysRunAsAdminText(inlineMissing, true);
        Check(inlineInserted == "app = { foo = \"bar\", always_run_as_admin = true } # inline\n",
            "case D inserts missing key into inline table");
        Check(AppLifecycle.ReadAlwaysRunAsAdminText(inlineInserted), "case D inserted reads true");

        string inlineEmpty = "app = {}\n";
        string inlineEmptyUpdated = AppLifecycle.SetAlwaysRunAsAdminText(inlineEmpty, true);
        Check(inlineEmptyUpdated == "app = { always_run_as_admin = true }\n", "case D inserts into empty inline table");
        Check(AppLifecycle.ReadAlwaysRunAsAdminText(inlineEmptyUpdated), "case D empty reads true");

        string inlineTrailingComma = "app = { foo = 1, }\n";
        string inlineTrailingUpdated = AppLifecycle.SetAlwaysRunAsAdminText(inlineTrailingComma, true);
        Check(inlineTrailingUpdated == "app = { foo = 1, always_run_as_admin = true }\n",
            "case D respects trailing comma in inline table");

        string noAppLf = "[layout]\nstyle = \"niri\"\n";
        string appendedLf = AppLifecycle.SetAlwaysRunAsAdminText(noAppLf, true);
        Check(appendedLf == "[layout]\nstyle = \"niri\"\n\n[app]\nalways_run_as_admin = true\n",
            "case E appends [app] with LF and blank line");

        string noAppNoNl = "[layout]\nstyle = \"niri\"";
        string appendedNoNl = AppLifecycle.SetAlwaysRunAsAdminText(noAppNoNl, true);
        Check(appendedNoNl == "[layout]\nstyle = \"niri\"\n\n[app]\nalways_run_as_admin = true\n",
            "case E adds newline and blank line when missing");

        string noAppTrailingBlank = "[layout]\nstyle = \"niri\"\n\n";
        string appendedBlank = AppLifecycle.SetAlwaysRunAsAdminText(noAppTrailingBlank, true);
        Check(appendedBlank == "[layout]\nstyle = \"niri\"\n\n[app]\nalways_run_as_admin = true\n",
            "case E does not double blank line");

        string noAppCrlf = "[layout]\r\nstyle = \"niri\"\r\n";
        string appendedCrlf = AppLifecycle.SetAlwaysRunAsAdminText(noAppCrlf, true);
        Check(appendedCrlf == "[layout]\r\nstyle = \"niri\"\r\n\r\n[app]\r\nalways_run_as_admin = true\r\n",
            "case E preserves CRLF line endings");

        string rulesDoc = "# top comment\n[layout]\nstyle = \"niri\"\n\n[[rules]]\napp = \"notepad.exe\"\nmode = \"float\"\n";
        string r1 = AppLifecycle.SetAlwaysRunAsAdminText(rulesDoc, true);
        string r2 = AppLifecycle.SetAlwaysRunAsAdminText(r1, false);
        string r3 = AppLifecycle.SetAlwaysRunAsAdminText(r2, true);
        Check(AppLifecycle.ReadAlwaysRunAsAdminText(r1), "round-trip step 1 true");
        Check(!AppLifecycle.ReadAlwaysRunAsAdminText(r2), "round-trip step 2 false");
        Check(AppLifecycle.ReadAlwaysRunAsAdminText(r3), "round-trip step 3 true");
        Check(r3.Contains("[[rules]]") && r3.Contains("# top comment") && r3.Contains("app = \"notepad.exe\""),
            "round-trip preserves [[rules]] and comments");
        Check(r1 == r3, "round-trip true -> false -> true is stable");

        string[] samples = {
            "",
            "[layout]\nstyle = \"niri\"\n",
            "[app]\nalways_run_as_admin = false\n",
            "[app]\nother = 1\n",
            "app.always_run_as_admin = false\n",
            "app = { always_run_as_admin = false }\n",
            "app = { foo = \"bar\" }\n",
            "app = {}\n",
            "[layout]\r\nstyle = \"niri\"\r\n"
        };
        for (int i = 0; i < samples.Length; ++i)
        {
            Check(AppLifecycle.ReadAlwaysRunAsAdminText(AppLifecycle.SetAlwaysRunAsAdminText(samples[i], true)),
                "sample " + i + " round-trips true");
            Check(!AppLifecycle.ReadAlwaysRunAsAdminText(AppLifecycle.SetAlwaysRunAsAdminText(samples[i], false)),
                "sample " + i + " round-trips false");
        }
    }

    static void WriteTests(string root)
    {
        string nestedDir = Path.Combine(root, "nested", "config");
        string target = Path.Combine(nestedDir, "config.toml");

        AppLifecycle.WriteAlwaysRunAsAdmin(target, true);
        Check(File.Exists(target), "WriteAlwaysRunAsAdmin creates missing parent dirs and file");
        Check(AppLifecycle.ReadAlwaysRunAsAdmin(target), "WriteAlwaysRunAsAdmin writes true");
        byte[] bytes = File.ReadAllBytes(target);
        Check(!(bytes.Length >= 3 && bytes[0] == 0xEF && bytes[1] == 0xBB && bytes[2] == 0xBF),
            "WriteAlwaysRunAsAdmin writes UTF-8 without BOM on create");
        Check(Directory.GetFiles(nestedDir, "*.tmp").Length == 0, "no leftover .tmp file on create");

        AppLifecycle.WriteAlwaysRunAsAdmin(target, false);
        Check(!AppLifecycle.ReadAlwaysRunAsAdmin(target), "WriteAlwaysRunAsAdmin updates existing file to false");
        bytes = File.ReadAllBytes(target);
        Check(!(bytes.Length >= 3 && bytes[0] == 0xEF && bytes[1] == 0xBB && bytes[2] == 0xBF),
            "WriteAlwaysRunAsAdmin writes UTF-8 without BOM on update");
        Check(Directory.GetFiles(nestedDir, "*.tmp").Length == 0, "no leftover .tmp file on update");

        string bomFile = Path.Combine(root, "bom.toml");
        File.WriteAllBytes(bomFile, Encoding.UTF8.GetPreamble());
        File.AppendAllText(bomFile, "[app]\nalways_run_as_admin = true\n", new UTF8Encoding(false));
        AppLifecycle.WriteAlwaysRunAsAdmin(bomFile, false);
        Check(!AppLifecycle.ReadAlwaysRunAsAdmin(bomFile), "WriteAlwaysRunAsAdmin handles BOM input file");
        bytes = File.ReadAllBytes(bomFile);
        Check(!(bytes.Length >= 3 && bytes[0] == 0xEF && bytes[1] == 0xBB && bytes[2] == 0xBF),
            "WriteAlwaysRunAsAdmin strips BOM when rewriting");

        bool threw = false;
        try { AppLifecycle.WriteAlwaysRunAsAdmin("", true); }
        catch (ArgumentException) { threw = true; }
        Check(threw, "WriteAlwaysRunAsAdmin rejects empty path");

        threw = false;
        try { AppLifecycle.WriteAlwaysRunAsAdmin(null, true); }
        catch (ArgumentException) { threw = true; }
        Check(threw, "WriteAlwaysRunAsAdmin rejects null path");
    }

    static void AdminSafetyTests(string root)
    {
        string[] supported = {
            null,
            "",
            "[app]\nalways_run_as_admin = false\n",
            "app.always_run_as_admin = false\n",
            "app = { always_run_as_admin = false }\n",
            "[bar_compat]\ntrusted_clients = [\n  \"a.exe\",\n]\n[app]\nalways_run_as_admin = false\n"
        };
        for (int i = 0; i < supported.Length; ++i)
            Check(AppLifecycle.CanSafelyEditAdmin(supported[i]), "CanSafelyEditAdmin accepts supported sample " + i);

        string[][] rejected = {
            new string[] { "multiline literal string with fake [app]",
                "[input]\nbare_win_message = '''\n[app]\nalways_run_as_admin = false\n'''\n" },
            new string[] { "multiline basic string with fake [app]",
                "[input]\nbare_win_message = \"\"\"\n[app]\nalways_run_as_admin = false\n\"\"\"\n" },
            new string[] { "escaped quoted table header",
                "[\"a\\u0070p\"]\nalways_run_as_admin = true\n" },
            new string[] { "double-quoted table header",
                "[\"app\"]\nalways_run_as_admin = false\n" },
            new string[] { "single-quoted table header",
                "['app']\nalways_run_as_admin = false\n" },
            new string[] { "escaped quoted key",
                "[app]\n\"always\\u005frun_as_admin\" = false\n" },
            new string[] { "duplicate empty [app] sections",
                "[app]\n[app]\n" },
            new string[] { "duplicate [app] sections with key",
                "[app]\nalways_run_as_admin = false\n[app]\n" },
            new string[] { "conflicting dotted and [app] table",
                "app.always_run_as_admin = false\n[app]\n" },
            new string[] { "unclosed bracket array",
                "[bar_compat]\ntrusted_clients = [\n  \"a.exe\",\n" }
        };

        for (int i = 0; i < rejected.Length; ++i)
        {
            string label = rejected[i][0];
            string toml = rejected[i][1];
            Check(!AppLifecycle.CanSafelyEditAdmin(toml), "CanSafelyEditAdmin rejects " + label);
            bool threw = false;
            try { AppLifecycle.SetAlwaysRunAsAdminText(toml, true); }
            catch (InvalidOperationException) { threw = true; }
            Check(threw, "SetAlwaysRunAsAdminText throws for " + label);
        }

        string safetyDir = Path.Combine(root, "safety");
        Directory.CreateDirectory(safetyDir);
        string unsupportedPath = ConfigFile(safetyDir, "unsupported.toml", rejected[0][1]);
        bool writeThrew = false;
        try { AppLifecycle.WriteAlwaysRunAsAdmin(unsupportedPath, true); }
        catch (InvalidOperationException) { writeThrew = true; }
        Check(writeThrew, "WriteAlwaysRunAsAdmin rejects unsupported TOML");
        Check(File.ReadAllText(unsupportedPath, Encoding.UTF8) == rejected[0][1],
            "WriteAlwaysRunAsAdmin leaves unsupported file untouched");
        Check(Directory.GetFiles(safetyDir, "*.tmp").Length == 0,
            "WriteAlwaysRunAsAdmin leaves no .tmp file on rejected TOML");

        string fallbackPath = ConfigFile(safetyDir, "fallback.toml", "[app]\nalways_run_as_admin = false\n");
        AppLifecycle.WriteAlwaysRunAsAdmin(fallbackPath, true, null);
        Check(AppLifecycle.ReadAlwaysRunAsAdmin(fallbackPath), "WriteAlwaysRunAsAdmin succeeds with null enginePath");
        AppLifecycle.WriteAlwaysRunAsAdmin(fallbackPath, false, Path.Combine(safetyDir, "missing-motionwm.exe"));
        Check(!AppLifecycle.ReadAlwaysRunAsAdmin(fallbackPath), "WriteAlwaysRunAsAdmin succeeds with missing enginePath");
        Check(Directory.GetFiles(safetyDir, "*.tmp").Length == 0, "no .tmp left after missing-engine fallback");

        string selfExe = Assembly.GetExecutingAssembly().Location;
        string badValidatedContent = "[app]\nalways_run_as_admin = false\n[layout]\nstyle = \"invalid_marker\"\n";
        string stubFailPath = ConfigFile(safetyDir, "stub-fail.toml", badValidatedContent);
        string stubError = null;
        try { AppLifecycle.WriteAlwaysRunAsAdmin(stubFailPath, true, selfExe); }
        catch (InvalidOperationException ex) { stubError = ex.Message; }
        Check(stubError != null && stubError.IndexOf("simulated validation error", StringComparison.Ordinal) >= 0,
            "WriteAlwaysRunAsAdmin surfaces engine config-check failure");
        Check(File.ReadAllText(stubFailPath, Encoding.UTF8) == badValidatedContent,
            "WriteAlwaysRunAsAdmin leaves original file untouched when config-check fails");
        Check(Directory.GetFiles(safetyDir, "*.tmp").Length == 0,
            "WriteAlwaysRunAsAdmin removes .tmp file when config-check fails");

        string stubPassPath = ConfigFile(safetyDir, "stub-pass.toml", "[app]\nalways_run_as_admin = false\n");
        AppLifecycle.WriteAlwaysRunAsAdmin(stubPassPath, true, selfExe);
        Check(AppLifecycle.ReadAlwaysRunAsAdmin(stubPassPath),
            "WriteAlwaysRunAsAdmin replaces file when config-check succeeds");
        Check(Directory.GetFiles(safetyDir, "*.tmp").Length == 0,
            "WriteAlwaysRunAsAdmin leaves no .tmp file when config-check succeeds");

        string enginePath = FindEngineBinary();
        if (enginePath != null)
        {
            string badEngineToml = "[layout]\nstyle = \"bogus\"\n";
            string badEnginePath = ConfigFile(safetyDir, "engine-fail.toml", badEngineToml);
            bool engineRejected = false;
            try { AppLifecycle.WriteAlwaysRunAsAdmin(badEnginePath, true, enginePath); }
            catch (InvalidOperationException) { engineRejected = true; }
            Check(engineRejected, "WriteAlwaysRunAsAdmin rejects invalid TOML via real motionwm.exe config-check");
            Check(File.ReadAllText(badEnginePath, Encoding.UTF8) == badEngineToml,
                "WriteAlwaysRunAsAdmin leaves original file untouched on real config-check failure");
            Check(Directory.GetFiles(safetyDir, "*.tmp").Length == 0,
                "WriteAlwaysRunAsAdmin removes .tmp file on real config-check failure");
        }
    }

    static string FindEngineBinary()
    {
        string[] bases = {
            Directory.GetCurrentDirectory(),
            Path.GetDirectoryName(Directory.GetCurrentDirectory())
        };
        string[] relative = {
            Path.Combine("target", "release", "motionwm.exe"),
            Path.Combine("target", "debug", "motionwm.exe")
        };
        for (int b = 0; b < bases.Length; ++b)
        {
            if (String.IsNullOrEmpty(bases[b])) continue;
            for (int r = 0; r < relative.Length; ++r)
            {
                string candidate = Path.Combine(bases[b], relative[r]);
                if (File.Exists(candidate)) return candidate;
            }
        }
        return null;
    }

    static string[] SplitCommandLine(string commandLine)
    {
        var parts = new List<string>();
        var current = new StringBuilder();
        bool inQuotes = false;
        bool hasToken = false;
        for (int i = 0; i < commandLine.Length; ++i)
        {
            char c = commandLine[i];
            if (c == '"')
            {
                inQuotes = !inQuotes;
                hasToken = true;
            }
            else if (!inQuotes && Char.IsWhiteSpace(c))
            {
                if (hasToken)
                {
                    parts.Add(current.ToString());
                    current.Length = 0;
                    hasToken = false;
                }
            }
            else
            {
                current.Append(c);
                hasToken = true;
            }
        }
        if (hasToken) parts.Add(current.ToString());
        return parts.ToArray();
    }

    static void ArgsTests()
    {
        TrayLaunchOptions empty = AppLifecycle.ParseArgs(null);
        Check(!empty.Exit && !empty.Reload && empty.WaitPid == 0 && !empty.ElevatedRelaunch
            && !empty.SyncStartup && !empty.InstallStartupTask && empty.ExpectedSid == null
            && empty.HandoffEvent == null,
            "ParseArgs handles null array");

        empty = AppLifecycle.ParseArgs(new string[0]);
        Check(!empty.Exit && !empty.Reload && empty.WaitPid == 0 && !empty.ElevatedRelaunch
            && !empty.SyncStartup && !empty.InstallStartupTask && empty.ExpectedSid == null
            && empty.HandoffEvent == null,
            "ParseArgs handles empty array");

        TrayLaunchOptions all = AppLifecycle.ParseArgs(new string[] {
            "--exit", "--reload", "--wait-pid", "4321",
            "--elevated-relaunch", "--sync-startup",
            "--install-startup-task", "--expected-sid", "S-1-5-21-123-456-789-1001",
            "--handoff-event", @"Local\MotionWMTray.Handoff.abc"
        });
        Check(all.Exit && all.Reload && all.WaitPid == 4321 && all.ElevatedRelaunch
            && all.SyncStartup && all.InstallStartupTask
            && all.ExpectedSid == "S-1-5-21-123-456-789-1001"
            && all.HandoffEvent == @"Local\MotionWMTray.Handoff.abc",
            "ParseArgs parses all supported flags");

        TrayLaunchOptions bad = AppLifecycle.ParseArgs(new string[] {
            "--unknown", null, "", "--wait-pid", "0", "--reload",
            "--wait-pid", "-9", "--wait-pid", "abc", "--expected-sid", "--handoff-event"
        });
        Check(bad.WaitPid == 0 && bad.Reload && bad.ExpectedSid == null && bad.HandoffEvent == null,
            "ParseArgs ignores invalid/malformed args without throwing");

        TrayLaunchOptions dangling = AppLifecycle.ParseArgs(new string[] { "--wait-pid", "--sync-startup" });
        Check(dangling.WaitPid == 0 && dangling.SyncStartup, "ParseArgs does not swallow flag after --wait-pid");

        TrayLaunchOptions danglingHandoff = AppLifecycle.ParseArgs(new string[] { "--handoff-event", "--sync-startup" });
        Check(danglingHandoff.HandoffEvent == null && danglingHandoff.SyncStartup,
            "ParseArgs does not swallow flag after --handoff-event");

        Check(AppLifecycle.BuildRelaunchArgs(0, false, false) == "", "BuildRelaunchArgs empty when nothing set");
        Check(AppLifecycle.BuildRelaunchArgs(-5, false, false) == "", "BuildRelaunchArgs ignores negative pid");
        Check(AppLifecycle.BuildRelaunchArgs(0, false, false, null, "") == "",
            "5-arg BuildRelaunchArgs omits empty expectedSid and handoffEvent");

        string built = AppLifecycle.BuildRelaunchArgs(1234, true, true);
        Check(built == "--wait-pid 1234 --elevated-relaunch --sync-startup", "BuildRelaunchArgs formats all flags");
        TrayLaunchOptions roundTrip = AppLifecycle.ParseArgs(built.Split(' '));
        Check(roundTrip.WaitPid == 1234 && roundTrip.ElevatedRelaunch && roundTrip.SyncStartup
            && !roundTrip.Exit && !roundTrip.Reload && !roundTrip.InstallStartupTask
            && roundTrip.ExpectedSid == null && roundTrip.HandoffEvent == null,
            "BuildRelaunchArgs round-trips through ParseArgs");

        string builtPartial = AppLifecycle.BuildRelaunchArgs(99, false, true);
        Check(builtPartial == "--wait-pid 99 --sync-startup", "BuildRelaunchArgs omits unset flags");
        TrayLaunchOptions rtPartial = AppLifecycle.ParseArgs(builtPartial.Split(' '));
        Check(rtPartial.WaitPid == 99 && !rtPartial.ElevatedRelaunch && rtPartial.SyncStartup,
            "partial BuildRelaunchArgs round-trips through ParseArgs");

        string sid = "S-1-5-21-123-456-789-1001";
        string handoff = @"Local\MotionWMTray.Handoff." + Guid.NewGuid().ToString("N");
        string builtFull = AppLifecycle.BuildRelaunchArgs(5678, true, true, sid, handoff);
        Check(builtFull == "--wait-pid 5678 --elevated-relaunch --sync-startup --expected-sid \"" + sid + "\" --handoff-event \"" + handoff + "\"",
            "5-arg BuildRelaunchArgs formats expectedSid and handoffEvent");
        TrayLaunchOptions rtFull = AppLifecycle.ParseArgs(SplitCommandLine(builtFull));
        Check(rtFull.WaitPid == 5678 && rtFull.ElevatedRelaunch && rtFull.SyncStartup
            && rtFull.ExpectedSid == sid && rtFull.HandoffEvent == handoff,
            "5-arg BuildRelaunchArgs round-trips through ParseArgs");
    }

    static void SidAndHandoffTests()
    {
        string sid = AppLifecycle.CurrentUserSid();
        Check(!String.IsNullOrEmpty(sid) && sid.StartsWith("S-", StringComparison.Ordinal),
            "CurrentUserSid returns non-empty Windows SID");
        Check(AppLifecycle.MatchesExpectedSid(null), "MatchesExpectedSid(null) returns true");
        Check(AppLifecycle.MatchesExpectedSid(""), "MatchesExpectedSid(\"\") returns true");
        Check(AppLifecycle.MatchesExpectedSid(sid), "MatchesExpectedSid(CurrentUserSid()) returns true");
        Check(!AppLifecycle.MatchesExpectedSid("S-1-5-21-0-0-0-999999"),
            "MatchesExpectedSid rejects mismatched SID");

        Check(!AppLifecycle.SignalHandoffEvent(null), "SignalHandoffEvent(null) returns false");
        Check(!AppLifecycle.SignalHandoffEvent(""), "SignalHandoffEvent(\"\") returns false");
        string missingEvent = @"Local\MotionWMTray.Missing." + Guid.NewGuid().ToString("N");
        Check(!AppLifecycle.SignalHandoffEvent(missingEvent), "SignalHandoffEvent returns false for missing event");

        string realEvent = @"Local\MotionWMTray.TestHandoff." + Guid.NewGuid().ToString("N");
        using (var handle = new EventWaitHandle(false, EventResetMode.ManualReset, realEvent))
        {
            Check(!handle.WaitOne(0), "temporary handoff event starts unsignaled");
            Check(AppLifecycle.SignalHandoffEvent(realEvent), "SignalHandoffEvent returns true for live event");
            Check(handle.WaitOne(0), "SignalHandoffEvent signals live EventWaitHandle");
        }
    }

    static void WaitAndLaunchTests(string root)
    {
        bool threw = false;
        try
        {
            AppLifecycle.WaitForProcessExit(0, 100);
            AppLifecycle.WaitForProcessExit(-1, 100);
            AppLifecycle.WaitForProcessExit(1234, 0);
            AppLifecycle.WaitForProcessExit(Int32.MaxValue, 100);
        }
        catch (Exception) { threw = true; }
        Check(!threw, "WaitForProcessExit tolerates invalid and non-existent pids");

        string cmdExe = Path.Combine(Environment.SystemDirectory, "cmd.exe");
        var info = new ProcessStartInfo(cmdExe, "/c exit 0");
        info.UseShellExecute = false;
        info.CreateNoWindow = true;
        int pid;
        using (Process p = Process.Start(info))
        {
            pid = p.Id;
            AppLifecycle.WaitForProcessExit(pid, 5000);
            Check(p.HasExited, "WaitForProcessExit waits for real short-lived process");
        }

        string missingExe = Path.Combine(root, "does-not-exist.exe");
        LaunchResult missing = AppLifecycle.LaunchTrayProcess(missingExe, root, "", false, false);
        Check(missing != null && missing.Status == LaunchStatus.Failed && !String.IsNullOrEmpty(missing.ErrorMessage),
            "LaunchTrayProcess returns Failed for missing exe");

        LaunchResult missingNull = AppLifecycle.LaunchTrayProcess(null, root, "", true, false);
        Check(missingNull != null && missingNull.Status == LaunchStatus.Failed && !String.IsNullOrEmpty(missingNull.ErrorMessage),
            "LaunchTrayProcess returns Failed for null exe");

        LaunchResult installMissing = AppLifecycle.RunElevatedStartupTaskInstall(missingExe, root, "S-1-5-21-1");
        Check(installMissing != null && installMissing.Status == LaunchStatus.Failed && !String.IsNullOrEmpty(installMissing.ErrorMessage),
            "RunElevatedStartupTaskInstall returns Failed for missing exe");
    }

    public static void Main(string[] args)
    {
        if (args != null && args.Length >= 2 && String.Equals(args[0], "config-check", StringComparison.Ordinal))
        {
            string target = args[1];
            for (int i = 1; i < args.Length; ++i)
            {
                if (String.Equals(args[i], "--root", StringComparison.Ordinal) || String.Equals(args[i], "--path", StringComparison.Ordinal))
                {
                    ++i;
                    continue;
                }
                target = args[i];
                break;
            }
            string cfg = File.ReadAllText(target, Encoding.UTF8);
            if (cfg.IndexOf("invalid_marker", StringComparison.Ordinal) >= 0)
            {
                Console.Error.WriteLine("simulated validation error");
                Environment.ExitCode = 1;
                return;
            }
            Environment.ExitCode = 0;
            return;
        }

        string root = Path.Combine(Path.GetTempPath(), "MotionWM-LifecycleTests-" + Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(root);
        try
        {
            ReadTests(root);
            SetTextTests();
            WriteTests(root);
            AdminSafetyTests(root);
            ArgsTests();
            SidAndHandoffTests();
            WaitAndLaunchTests(root);
            Console.WriteLine("All " + passed + " lifecycle checks passed.");
        }
        finally
        {
            try { if (Directory.Exists(root)) Directory.Delete(root, true); }
            catch (Exception) { }
        }
    }
}
