using System;
using System.Diagnostics;
using System.Drawing;
using System.IO;
using System.Threading;
using System.Threading.Tasks;
using System.Windows.Forms;

sealed class MotionWMTray : ApplicationContext
{
    static readonly string Config = Path.Combine(
        Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData), "MotionWM", "config.toml");
    static readonly string StartMenuLink = Path.Combine(
        Environment.GetFolderPath(Environment.SpecialFolder.Programs), "MotionWM.lnk");
    static readonly string StartupLink = Path.Combine(
        Environment.GetFolderPath(Environment.SpecialFolder.Startup,
            Environment.SpecialFolderOption.DoNotVerify), "MotionWM.lnk");

    readonly NotifyIcon tray = new NotifyIcon();
    readonly ContextMenu menu = new ContextMenu();
    readonly MenuItem tiling = new MenuItem();
    readonly MenuItem pause = new MenuItem("Pause / Resume");
    readonly MenuItem reload = new MenuItem("Reload config");
    WincastShortcut shortcut;
    RegisteredWaitHandle resume;
    Task session;
    bool exiting;

    [STAThread]
    static void Main()
    {
        bool first;
        using (var start = new EventWaitHandle(false, EventResetMode.AutoReset, @"Local\MotionWMTray.Start", out first))
        {
            if (!first)
            {
                start.Set();
                return;
            }
            Application.EnableVisualStyles();
            using (var context = new MotionWMTray(start))
                Application.Run(context);
        }
    }

    MotionWMTray(EventWaitHandle start)
    {
        tiling.Click += delegate { if (session == null) StartSession(); else StopSession(false); };
        pause.Click += delegate { Command("pause"); };
        reload.Click += delegate { Command("reload"); };
        menu.MenuItems.AddRange(new[] { tiling, pause, reload });
        menu.MenuItems.Add("Settings...", delegate {
            try {
                Process.Start(Path.Combine(Application.StartupPath, "MotionWMSettings.exe"), "--config \"" + Config + "\"");
            } catch (Exception ex) {
                tray.ShowBalloonTip(5000, "Could not open settings", ex.Message, ToolTipIcon.Error);
            }
        });
        menu.MenuItems.Add("Edit config", EditConfig);
        menu.MenuItems.Add("-");
        var startup = menu.MenuItems.Add("Start with Windows", ToggleStartup);
        menu.Popup += delegate { startup.Checked = File.Exists(StartupLink); };
        menu.MenuItems.Add("Exit", delegate { StopSession(true); });

        tray.Text = "MotionWM";
        tray.Icon = Icon.ExtractAssociatedIcon(Application.ExecutablePath) ?? SystemIcons.Application;
        tray.ContextMenu = menu;
        EventHandler ready = null;
        ready = delegate
        {
            Application.Idle -= ready;
            var ui = SynchronizationContext.Current ?? new WindowsFormsSynchronizationContext();
            resume = ThreadPool.RegisterWaitForSingleObject(start,
                delegate { ui.Post(delegate { StartSession(); }, null); }, null, Timeout.Infinite, false);
            tray.Visible = true;
            StartSession();
        };
        Application.Idle += ready;
    }

    async void StartSession()
    {
        if (session != null || exiting) return;
        if (shortcut != null)
        {
            shortcut.Dispose();
            shortcut = null;
        }
        tiling.Text = "Stop tiling";
        tray.Text = "MotionWM";
        pause.Enabled = reload.Enabled = true;
        session = RunEngine("session --opt-in --config \"" + Config + "\"");
        string failure = null;
        try
        {
            await session;
        }
        catch (Exception ex) { failure = ex.Message; }
        session = null;
        if (exiting)
        {
            ExitThread();
            return;
        }

        tiling.Text = "Start tiling";
        tiling.Enabled = true;
        pause.Enabled = reload.Enabled = false;
        tray.Text = "MotionWM - tiling stopped";
        try { shortcut = new WincastShortcut(); }
        catch (Exception ex) { tray.ShowBalloonTip(5000, "Wincast shortcut unavailable", ex.Message, ToolTipIcon.Error); }
        if (failure != null)
            tray.ShowBalloonTip(5000, "MotionWM session failed", failure + "\n" + Config, ToolTipIcon.Error);
    }

    async void StopSession(bool quit)
    {
        if (session == null)
        {
            ExitThread();
            return;
        }
        exiting |= quit;
        if (!tiling.Enabled) return;
        tiling.Enabled = false;
        var stopping = session;
        try
        {
            var deadline = Stopwatch.StartNew();
            Exception lastError = null;
            while (!stopping.IsCompleted && deadline.ElapsedMilliseconds < 5000)
            {
                try
                {
                    await RunEngine("stop");
                    lastError = null;
                }
                catch (Exception ex)
                {
                    // The session may still be initializing its stop endpoints during early startup.
                    lastError = ex;
                }
                if (stopping.IsCompleted) break;
                int remaining = Math.Max(1, 5000 - (int)deadline.ElapsedMilliseconds);
                await Task.WhenAny(stopping, Task.Delay(Math.Min(200, remaining)));
            }
            if (!stopping.IsCompleted)
                throw lastError ?? new TimeoutException("MotionWM is still running. Retry Stop tiling.");
        }
        catch (Exception ex)
        {
            if (session != stopping) return;
            exiting = false;
            tiling.Enabled = true;
            tray.ShowBalloonTip(5000, "Could not stop MotionWM", ex.Message, ToolTipIcon.Error);
        }
    }

    static string AppendLine(string tail, string line)
    {
        if (String.IsNullOrWhiteSpace(line)) return tail;
        string text = tail == null ? line : tail + Environment.NewLine + line;
        return text.Length <= 2048 ? text : text.Substring(text.Length - 2048);
    }

    static Task RunEngine(string arguments)
    {
        return Task.Run(delegate
        {
            var info = new ProcessStartInfo(Path.Combine(Application.StartupPath, "motionwm.exe"), arguments)
            {
                WorkingDirectory = Application.StartupPath,
                UseShellExecute = false,
                CreateNoWindow = true,
                RedirectStandardOutput = true,
                RedirectStandardError = true,
                StandardOutputEncoding = System.Text.Encoding.UTF8,
                StandardErrorEncoding = System.Text.Encoding.UTF8
            };
            if (!File.Exists(info.FileName))
                throw new FileNotFoundException("Missing " + info.FileName);
            using (var process = new Process { StartInfo = info })
            {
                // Keep multiline config errors without storing an entire session's output.
                string output = null, error = null;
                process.OutputDataReceived += (s, e) => output = AppendLine(output, e.Data);
                process.ErrorDataReceived += (s, e) => error = AppendLine(error, e.Data);
                process.Start();
                process.BeginOutputReadLine();
                process.BeginErrorReadLine();
                process.WaitForExit();
                if (process.ExitCode != 0)
                    throw new InvalidOperationException(error ?? output ??
                        "motionwm.exe exited with code " + process.ExitCode);
            }
        });
    }

    async void Command(string command)
    {
        try { await RunEngine(command); }
        catch (Exception ex) { tray.ShowBalloonTip(5000, "MotionWM", ex.Message, ToolTipIcon.Error); }
    }

    void EditConfig(object sender, EventArgs args)
    {
        try
        {
            Process.Start(Path.Combine(Environment.SystemDirectory, "notepad.exe"), "\"" + Config + "\"");
        }
        catch (Exception ex) { tray.ShowBalloonTip(5000, "MotionWM", ex.Message, ToolTipIcon.Error); }
    }

    void ToggleStartup(object sender, EventArgs args)
    {
        try
        {
            if (File.Exists(StartupLink))
                File.Delete(StartupLink);
            else
            {
                Directory.CreateDirectory(Path.GetDirectoryName(StartupLink));
                File.Copy(StartMenuLink, StartupLink);
            }
        }
        catch (Exception ex) { tray.ShowBalloonTip(5000, "MotionWM", ex.Message, ToolTipIcon.Error); }
    }

    protected override void Dispose(bool disposing)
    {
        if (disposing)
        {
            if (resume != null) resume.Unregister(null);
            if (shortcut != null) shortcut.Dispose();
            tray.Dispose();
            menu.Dispose();
        }
        base.Dispose(disposing);
    }
}
