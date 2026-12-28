using System;
using System.Diagnostics;
using System.Drawing;
using System.IO;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Security.Principal;
using System.Threading;
using System.Threading.Tasks;
using System.Windows.Forms;

sealed class MotionWMTray : ApplicationContext
{
    const int ErrFileNotFound = unchecked((int)0x80070002);
    const int ErrPathNotFound = unchecked((int)0x80070003);
    const int ErrAccessDenied = unchecked((int)0x80070005);

    enum StartupTaskState { Missing, Disabled, Enabled }
    enum UpdateOp { Idle, Checking, Downloading, Launching }

    static readonly string Config = Path.Combine(
        Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData), "MotionWM", "config.toml");
    static readonly string StartMenuLink = Path.Combine(
        Environment.GetFolderPath(Environment.SpecialFolder.Programs), "MotionWM.lnk");
    static readonly string StartupLink = Path.Combine(
        Environment.GetFolderPath(Environment.SpecialFolder.Startup,
            Environment.SpecialFolderOption.DoNotVerify), "MotionWM.lnk");
    static readonly string StartupTask = StartupTaskName();

    readonly NotifyIcon tray = new NotifyIcon();
    readonly ContextMenu menu = new ContextMenu();
    readonly MenuItem tiling = new MenuItem();
    readonly MenuItem pause = new MenuItem("Pause / Resume");
    readonly MenuItem taskbar = new MenuItem("Toggle taskbar");
    readonly MenuItem reload = new MenuItem("Reload config");
    readonly MenuItem installUpdate = new MenuItem();
    readonly MenuItem checkUpdates = new MenuItem("Check for updates");
    readonly System.Windows.Forms.Timer rest = new System.Windows.Forms.Timer { Interval = 10000 };
    CancellationTokenSource updateCts = new CancellationTokenSource();
    SynchronizationContext uiContext;
    WincastShortcut shortcut;
    RegisteredWaitHandle resume, leave;
    Task session;
    UpdateInfo availableUpdate;
    UpdateOp updateOp = UpdateOp.Idle;
    Process activeInstaller;
    string activeInstallerTempDir;
    bool exiting;
    bool disposed;
    bool updateBalloonShown;

    const string StartSignal = @"Local\MotionWMTray.Start", ExitSignal = @"Local\MotionWMTray.Exit";

    [STAThread]
    static int Main(string[] args)
    {
        if (args.Length == 1 && args[0] == "--exit") return ExitRunning();
        PreferInteractivePriority();
        bool first;
        using (var start = new EventWaitHandle(false, EventResetMode.AutoReset, StartSignal, out first))
        {
            if (!first)
            {
                start.Set();
                return 0;
            }
            Application.EnableVisualStyles();
            using (var exit = new EventWaitHandle(false, EventResetMode.AutoReset, ExitSignal))
            using (var context = new MotionWMTray(start, exit))
                Application.Run(context);
        }
        return 0;
    }

    // The installer closes a running tray this way before it replaces the files.
    static int ExitRunning()
    {
        EventWaitHandle signal;
        try
        {
            if (!EventWaitHandle.TryOpenExisting(ExitSignal, out signal)) return 0;
            using (signal) signal.Set();
            for (int i = 0; i < 100; ++i)
            {
                if (!EventWaitHandle.TryOpenExisting(StartSignal, out signal)) return 0;
                signal.Dispose();
                Thread.Sleep(100);
            }
        }
        catch (UnauthorizedAccessException) { /* It runs as administrator, and this process does not. */ }
        return 1;
    }

    static void EnsureConfig()
    {
        string example = Path.Combine(Application.StartupPath, "config.example.toml");
        if (File.Exists(Config) || !File.Exists(example)) return;
        Directory.CreateDirectory(Path.GetDirectoryName(Config));
        File.Copy(example, Config);
    }

    // Wincast uses Above Normal (priority class 6). Keep the tray hook and the
    // engine it launches responsive under compositor load without requesting
    // the starvation risk of High or Realtime priority.
    static void PreferInteractivePriority()
    {
        try { Process.GetCurrentProcess().PriorityClass = ProcessPriorityClass.AboveNormal; }
        catch (Exception) { /* Priority is a performance hint, never a startup failure. */ }
    }

    [DllImport("kernel32.dll")]
    static extern bool SetProcessWorkingSetSize(IntPtr process, IntPtr least, IntPtr most);

    // An icon at rest needs next to nothing. The other 30 MB are left over from the start of
    // .NET or from the menu, so other programs can have them.
    void GiveMemoryBack()
    {
        rest.Stop();
        GC.Collect();
        using (var self = Process.GetCurrentProcess())
            SetProcessWorkingSetSize(self.Handle, new IntPtr(-1), new IntPtr(-1));
    }

    MotionWMTray(EventWaitHandle start, EventWaitHandle exit)
    {
        rest.Tick += delegate { GiveMemoryBack(); };
        tiling.Click += delegate { if (session == null) StartSession(); else StopSession(false); };
        pause.Click += delegate { Command("pause"); };
        taskbar.Click += delegate { Command("taskbar"); };
        reload.Click += delegate { Command("reload"); };
        menu.MenuItems.AddRange(new[] { tiling, pause, taskbar, reload });
        menu.MenuItems.Add("Settings...", delegate {
            try {
                Process.Start(Path.Combine(Application.StartupPath, "MotionWMSettings.exe"), "--config \"" + Config + "\"");
            } catch (Exception ex) {
                ShowBalloon(5000, "Could not open settings", ex.Message, ToolTipIcon.Error, false);
            }
        });
        menu.MenuItems.Add("Edit config", EditConfig);
        installUpdate.Visible = false;
        installUpdate.Click += delegate { InstallUpdate(availableUpdate); };
        checkUpdates.Click += delegate { CheckForUpdates(true); };
        menu.MenuItems.Add(installUpdate);
        menu.MenuItems.Add(checkUpdates);
        menu.MenuItems.Add("-");
        RefreshUpdateMenu();
        var startup = menu.MenuItems.Add("Start with Windows", ToggleStartup);
        menu.Popup += delegate
        {
            startup.Checked = File.Exists(StartupLink) || IsStartupTaskEnabled();
            rest.Start();
        };
        menu.MenuItems.Add("Exit", delegate { StopSession(true); });

        tray.Text = "MotionWM";
        tray.Icon = Icon.ExtractAssociatedIcon(Application.ExecutablePath) ?? SystemIcons.Application;
        tray.ContextMenu = menu;
        tray.BalloonTipClicked += delegate
        {
            if (updateBalloonShown && availableUpdate != null && updateOp == UpdateOp.Idle && !IsInstallerAlive() && !exiting)
            {
                updateBalloonShown = false;
                InstallUpdate(availableUpdate);
            }
        };
        EventHandler ready = null;
        ready = delegate
        {
            Application.Idle -= ready;
            var ui = SynchronizationContext.Current ?? new WindowsFormsSynchronizationContext();
            uiContext = ui;
            resume = ThreadPool.RegisterWaitForSingleObject(start,
                delegate { ui.Post(delegate { StartSession(); }, null); }, null, Timeout.Infinite, false);
            leave = ThreadPool.RegisterWaitForSingleObject(exit,
                delegate { ui.Post(delegate { StopSession(true); }, null); }, null, Timeout.Infinite, false);
            tray.Visible = true;
            try { EnsureConfig(); }
            catch (Exception ex) { ShowBalloon(5000, "Could not create the configuration", ex.Message, ToolTipIcon.Error, false); }
            StartSession();
            Task.Run(delegate { AutoUpdater.CleanupOldDownloads(); });
            if (AutoUpdater.ReadCheckOnStartup(Config))
                ScheduleStartupUpdateCheck();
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
        pause.Enabled = taskbar.Enabled = reload.Enabled = true;
        rest.Start();
        session = RunEngine("session --opt-in --config \"" + Config + "\"");
        string failure = null;
        try
        {
            await session;
        }
        catch (Exception ex) { failure = ex.Message; }
        if (failure != null)
        {
            // A crash leaves the windows of other workspaces hidden. Its journal knows them.
            // If another session runs, they are its own.
            try { await RunEngine("recover --unless-running"); }
            catch (Exception) { /* The next start tries again. */ }
        }
        session = null;
        if (exiting)
        {
            ExitThread();
            return;
        }

        tiling.Text = "Start tiling";
        tiling.Enabled = true;
        pause.Enabled = taskbar.Enabled = reload.Enabled = false;
        tray.Text = "MotionWM - tiling stopped";
        try { shortcut = new WincastShortcut(); }
        catch (Exception ex) { ShowBalloon(5000, "Wincast shortcut unavailable", ex.Message, ToolTipIcon.Error, false); }
        if (failure != null)
            ShowBalloon(5000, "MotionWM session failed", failure + "\n" + Config, ToolTipIcon.Error, false);
    }

    async void ScheduleStartupUpdateCheck()
    {
        try
        {
            await Task.Delay(5000, updateCts.Token);
        }
        catch (OperationCanceledException)
        {
            return;
        }
        catch (ObjectDisposedException)
        {
            return;
        }
        if (exiting) return;
        CheckForUpdates(false);
    }

    void ShowBalloon(int ms, string title, string text, ToolTipIcon icon, bool isUpdate)
    {
        updateBalloonShown = isUpdate;
        tray.ShowBalloonTip(ms, title, text, icon);
    }

    static string UpdateInstallLabel(UpdateInfo update)
    {
        bool autoInstall = AutoUpdater.CanAutoInstall(Application.StartupPath, update);
        return (autoInstall ? "Install update " : "Download update ") + update.Tag;
    }

    bool IsInstallerAlive()
    {
        if (activeInstaller == null) return false;
        try { return !activeInstaller.HasExited; }
        catch (Exception) { return false; }
    }

    void RefreshUpdateMenu()
    {
        bool installerRunning = IsInstallerAlive();
        bool busy = exiting || updateOp != UpdateOp.Idle || installerRunning;
        checkUpdates.Enabled = !busy;
        checkUpdates.Text = updateOp == UpdateOp.Checking ? "Checking for updates..." : "Check for updates";
        installUpdate.Visible = availableUpdate != null;
        installUpdate.Enabled = !busy && availableUpdate != null;
        if (availableUpdate == null)
        {
            installUpdate.Text = "";
            return;
        }
        if (updateOp == UpdateOp.Downloading)
            installUpdate.Text = "Downloading " + availableUpdate.Tag + "...";
        else if (updateOp == UpdateOp.Launching || installerRunning)
            installUpdate.Text = "Starting installer...";
        else
            installUpdate.Text = UpdateInstallLabel(availableUpdate);
    }

    async void CheckForUpdates(bool manual)
    {
        if (exiting || updateOp != UpdateOp.Idle || IsInstallerAlive()) return;
        CancellationToken token = updateCts.Token;
        updateOp = UpdateOp.Checking;
        RefreshUpdateMenu();
        UpdateCheckResult result = null;
        try
        {
            result = await AutoUpdater.CheckAsync(AutoUpdater.CurrentVersion(), token);
        }
        catch (OperationCanceledException)
        {
            return;
        }
        catch (ObjectDisposedException)
        {
            return;
        }
        finally
        {
            if (updateOp == UpdateOp.Checking) updateOp = UpdateOp.Idle;
            RefreshUpdateMenu();
        }
        if (exiting || token.IsCancellationRequested || result == null) return;
        if (result.Status == UpdateCheckStatus.UpdateAvailable && result.Update != null)
        {
            UpdateInfo offered = result.Update;
            availableUpdate = offered;
            RefreshUpdateMenu();
            bool autoInstall = AutoUpdater.CanAutoInstall(Application.StartupPath, offered);
            if (!manual)
            {
                ShowBalloon(5000, "MotionWM " + offered.Tag + " is available",
                    autoInstall ? "Click here or choose Install update in the tray menu." : "Click here to open the release page.",
                    ToolTipIcon.Info, true);
            }
            else
            {
                DialogResult answer = MessageBox.Show(
                    "MotionWM " + offered.Tag + " is available.\n\n" +
                    (autoInstall ? "Download, verify, and install it now?" : "Open the release page on GitHub?"),
                    "MotionWM Update", MessageBoxButtons.YesNo, MessageBoxIcon.Information);
                if (answer == DialogResult.Yes && !exiting && updateOp == UpdateOp.Idle && !IsInstallerAlive())
                    InstallUpdate(offered);
            }
        }
        else if (result.Status == UpdateCheckStatus.UpToDate)
        {
            availableUpdate = null;
            RefreshUpdateMenu();
            if (manual)
                ShowBalloon(5000, "MotionWM is up to date",
                    "You are running MotionWM " + AutoUpdater.CurrentVersion() + ".", ToolTipIcon.Info, false);
        }
        else if (result.Status == UpdateCheckStatus.Error)
        {
            if (manual)
                ShowBalloon(5000, "Could not check for updates",
                    result.ErrorMessage ?? "Could not check for updates.", ToolTipIcon.Warning, false);
        }
    }

    async void InstallUpdate(UpdateInfo target)
    {
        if (exiting || updateOp != UpdateOp.Idle || IsInstallerAlive() || target == null) return;
        updateBalloonShown = false;
        if (!AutoUpdater.CanAutoInstall(Application.StartupPath, target))
        {
            if (!AutoUpdater.IsAllowedUrl(target.ReleaseUrl))
            {
                ShowBalloon(5000, "Update failed", "The update release address is not allowed.", ToolTipIcon.Error, false);
                return;
            }
            try
            {
                var info = new ProcessStartInfo(target.ReleaseUrl);
                info.UseShellExecute = true;
                Process.Start(info);
            }
            catch (Exception ex)
            {
                ShowBalloon(5000, "Update failed", ex.Message, ToolTipIcon.Error, false);
            }
            return;
        }
        updateOp = UpdateOp.Downloading;
        RefreshUpdateMenu();
        CancellationToken token = updateCts.Token;
        VerifiedInstaller verified = null;
        bool launched = false;
        try
        {
            ShowBalloon(5000, "Downloading MotionWM " + target.Tag,
                "MotionWM will restart once the download is verified.", ToolTipIcon.Info, false);
            verified = await AutoUpdater.DownloadAndVerifyInstallerAsync(target, token);
            if (exiting || token.IsCancellationRequested)
            {
                verified.DeleteArtifacts();
                return;
            }
            updateOp = UpdateOp.Launching;
            RefreshUpdateMenu();
            Process setup = AutoUpdater.LaunchInstaller(verified);
            launched = true;
            TrackActiveInstaller(setup, verified.TempDirectory);
        }
        catch (OperationCanceledException)
        {
            if (!launched && verified != null) verified.DeleteArtifacts();
            if (!exiting)
                ShowBalloon(5000, "Update failed", "The update download was cancelled.", ToolTipIcon.Error, false);
        }
        catch (Exception ex)
        {
            if (!launched && verified != null) verified.DeleteArtifacts();
            if (!exiting)
                ShowBalloon(5000, "Update failed", ex.Message, ToolTipIcon.Error, false);
        }
        finally
        {
            if (verified != null)
            {
                try { verified.Dispose(); }
                catch (Exception) { }
            }
            if (updateOp == UpdateOp.Downloading || updateOp == UpdateOp.Launching)
                updateOp = UpdateOp.Idle;
            RefreshUpdateMenu();
        }
    }

    void TrackActiveInstaller(Process setup, string tempDir)
    {
        activeInstaller = setup;
        activeInstallerTempDir = tempDir;
        SynchronizationContext context = uiContext ?? SynchronizationContext.Current;
        SendOrPostCallback notify = delegate { OnActiveInstallerExited(setup); };
        EventHandler onExited = delegate
        {
            if (context != null)
            {
                try { context.Post(notify, null); }
                catch (Exception) { }
            }
        };
        try
        {
            setup.EnableRaisingEvents = true;
            setup.Exited += onExited;
            if (setup.HasExited)
            {
                if (context != null) context.Post(notify, null);
                else OnActiveInstallerExited(setup);
            }
        }
        catch (Exception)
        {
            if (context != null) context.Post(notify, null);
            else OnActiveInstallerExited(setup);
        }
    }

    void OnActiveInstallerExited(Process setup)
    {
        if (disposed || activeInstaller != setup) return;
        int exitCode = -1;
        try { exitCode = setup.ExitCode; }
        catch (Exception) { }
        string tempDir = activeInstallerTempDir;
        activeInstaller = null;
        activeInstallerTempDir = null;
        try { setup.Dispose(); }
        catch (Exception) { }
        RefreshUpdateMenu();
        if (!exiting && exitCode != 0)
        {
            if (!String.IsNullOrEmpty(tempDir)) AutoUpdater.TryDeleteDirectory(tempDir);
            ShowBalloon(5000, "Update failed", "The installer exited with code " + exitCode + ".",
                ToolTipIcon.Error, false);
        }
    }

    void CancelUpdates()
    {
        try { updateCts.Cancel(); }
        catch (Exception) { }
    }

    void ResetUpdateCancellation()
    {
        try { updateCts.Dispose(); }
        catch (Exception) { }
        updateCts = new CancellationTokenSource();
    }

    async void StopSession(bool quit)
    {
        exiting |= quit;
        if (exiting)
        {
            CancelUpdates();
            RefreshUpdateMenu();
        }
        if (session == null)
        {
            ExitThread();
            return;
        }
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
            if (exiting)
            {
                exiting = false;
                ResetUpdateCancellation();
            }
            RefreshUpdateMenu();
            tiling.Enabled = true;
            ShowBalloon(5000, "Could not stop MotionWM", ex.Message, ToolTipIcon.Error, false);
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
        catch (Exception ex) { ShowBalloon(5000, "MotionWM", ex.Message, ToolTipIcon.Error, false); }
    }

    void EditConfig(object sender, EventArgs args)
    {
        try
        {
            Process.Start(Path.Combine(Environment.SystemDirectory, "notepad.exe"), "\"" + Config + "\"");
        }
        catch (Exception ex) { ShowBalloon(5000, "MotionWM", ex.Message, ToolTipIcon.Error, false); }
    }

    static string StartupTaskName()
    {
        using (var identity = WindowsIdentity.GetCurrent())
            return "MotionWM - " + identity.User.Value;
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
            task = folder.GetType().InvokeMember("GetTask", BindingFlags.InvokeMethod, null, folder, new object[] { StartupTask });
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

    static bool IsStartupTaskEnabled()
    {
        try { return QueryStartupTaskState() == StartupTaskState.Enabled; }
        catch { return false; }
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
            task = folder.GetType().InvokeMember("GetTask", BindingFlags.InvokeMethod, null, folder, new object[] { StartupTask });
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
        var mode = enabled ? "/ENABLE" : "/DISABLE";
        var info = new ProcessStartInfo(
            Path.Combine(Environment.SystemDirectory, "schtasks.exe"),
            "/Change /TN \"\\" + StartupTask + "\" " + mode)
        {
            UseShellExecute = true,
            Verb = "runas",
            WindowStyle = ProcessWindowStyle.Hidden
        };
        using (var process = Process.Start(info))
        {
            if (process == null)
                throw new InvalidOperationException("Could not start elevated schtasks.exe.");
            process.WaitForExit();
            if (process.ExitCode != 0)
                throw new InvalidOperationException("schtasks.exe exited with code " + process.ExitCode);
        }
    }

    // An unpacked copy has no Start menu entry to copy.
    static void CreateLink(string path)
    {
        const BindingFlags Call = BindingFlags.InvokeMethod, Set = BindingFlags.SetProperty;
        object shell = Activator.CreateInstance(Type.GetTypeFromProgID("WScript.Shell"));
        object link = shell.GetType().InvokeMember("CreateShortcut", Call, null, shell, new object[] { path });
        Type type = link.GetType();
        type.InvokeMember("TargetPath", Set, null, link, new object[] { Application.ExecutablePath });
        type.InvokeMember("WorkingDirectory", Set, null, link, new object[] { Application.StartupPath });
        type.InvokeMember("Save", Call, null, link, null);
    }

    void ToggleStartup(object sender, EventArgs args)
    {
        try
        {
            bool linkExists = File.Exists(StartupLink);
            StartupTaskState taskState = QueryStartupTaskState();
            if (linkExists || taskState == StartupTaskState.Enabled)
            {
                if (taskState == StartupTaskState.Enabled)
                    SetStartupTaskEnabled(false);
                if (linkExists)
                    File.Delete(StartupLink);
            }
            else if (taskState == StartupTaskState.Disabled)
            {
                SetStartupTaskEnabled(true);
            }
            else
            {
                Directory.CreateDirectory(Path.GetDirectoryName(StartupLink));
                if (File.Exists(StartMenuLink)) File.Copy(StartMenuLink, StartupLink);
                else CreateLink(StartupLink);
            }
        }
        catch (Exception ex) { ShowBalloon(5000, "MotionWM", ex.Message, ToolTipIcon.Error, false); }
    }

    protected override void Dispose(bool disposing)
    {
        if (disposing)
        {
            disposed = true;
            CancelUpdates();
            try { updateCts.Dispose(); }
            catch (Exception) { }
            if (activeInstaller != null)
            {
                try { activeInstaller.Dispose(); }
                catch (Exception) { }
                activeInstaller = null;
            }
            activeInstallerTempDir = null;
            if (resume != null) resume.Unregister(null);
            if (leave != null) leave.Unregister(null);
            if (shortcut != null) shortcut.Dispose();
            rest.Dispose();
            tray.Dispose();
            menu.Dispose();
        }
        base.Dispose(disposing);
    }
}
