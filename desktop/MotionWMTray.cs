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
    const int StartupUpdateDelayMs = 5000;
    const int PeriodicUpdateCheckMs = 4 * 60 * 60 * 1000;
    const int DeferredUpdateRetryMs = 30 * 1000;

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
    readonly MenuItem reloadApp = new MenuItem("Reload app");
    readonly MenuItem runAsAdmin = new MenuItem("Always open as administrator");
    readonly MenuItem installUpdate = new MenuItem();
    readonly MenuItem checkUpdates = new MenuItem("Check for updates");
    readonly System.Windows.Forms.Timer rest = new System.Windows.Forms.Timer { Interval = 10000 };
    readonly System.Windows.Forms.Timer updateTimer = new System.Windows.Forms.Timer { Interval = StartupUpdateDelayMs };
    readonly bool syncStartup;
    readonly string startupWarning;
    CancellationTokenSource updateCts = new CancellationTokenSource();
    SynchronizationContext uiContext;
    WincastShortcut shortcut;
    RegisteredWaitHandle resume, leave, reloadWait;
    Task session;
    UpdateInfo availableUpdate;
    UpdateInfo deferredAutoUpdate;
    string autoInstallAttemptedTag;
    string lastNotifiedTag;
    string deferredNoticeTag;
    UpdateOp updateOp = UpdateOp.Idle;
    Process activeInstaller;
    string activeInstallerTempDir;
    bool exiting;
    bool reloading;
    bool disposed;
    bool updateBalloonShown;
    bool lastAlwaysRunAsAdmin;
    bool dropElevationOnReload;

    [STAThread]
    static int Main(string[] args)
    {
        TrayLaunchOptions opts = AppLifecycle.ParseArgs(args);
        if (opts.Exit) return ExitRunning();
        if (opts.InstallStartupTask)
        {
            try
            {
                AppLifecycle.RegisterElevatedStartupTask(
                    StartupTask, Application.ExecutablePath, Application.StartupPath, opts.ExpectedSid);
                return 0;
            }
            catch (Exception)
            {
                return 1;
            }
        }
        if (opts.Reload)
        {
            int reloadResult = ReloadRunning();
            if (reloadResult >= 0) return reloadResult;
            bool reloadAdmin = AppLifecycle.ReadAlwaysRunAsAdmin(Config);
            bool reloadElevated = AutoUpdater.IsElevated();
            LaunchResult startResult = reloadAdmin && !reloadElevated
                ? AppLifecycle.LaunchElevatedWithHandoff(
                    Application.ExecutablePath,
                    Application.StartupPath,
                    0,
                    false,
                    AppLifecycle.CurrentUserSid(),
                    5000)
                : AppLifecycle.LaunchTrayProcess(
                    Application.ExecutablePath,
                    Application.StartupPath,
                    "",
                    reloadAdmin,
                    reloadElevated);
            if (startResult.Status == LaunchStatus.Started) return 0;
            if (startResult.Status == LaunchStatus.Cancelled) return AppLifecycle.ExitCodeCancelled;
            return 1;
        }
        if (!String.IsNullOrEmpty(opts.ExpectedSid) && !AppLifecycle.MatchesExpectedSid(opts.ExpectedSid))
            return AppLifecycle.ExitCodeAccountMismatch;
        if (!String.IsNullOrEmpty(opts.HandoffEvent))
            AppLifecycle.SignalHandoffEvent(opts.HandoffEvent);
        PreferInteractivePriority();
        if (opts.WaitPid > 0)
            AppLifecycle.WaitForProcessExit(opts.WaitPid, 15000);

        bool wantAdmin = AppLifecycle.ReadAlwaysRunAsAdmin(Config);
        bool isElevated = AutoUpdater.IsElevated();
        if (opts.WaitPid <= 0)
        {
            EventWaitHandle existing;
            try
            {
                if (EventWaitHandle.TryOpenExisting(AppLifecycle.StartSignal, out existing))
                {
                    using (existing) existing.Set();
                    return 0;
                }
            }
            catch (UnauthorizedAccessException)
            {
                if (wantAdmin && !isElevated && !opts.ElevatedRelaunch)
                {
                    string expectedSid = !String.IsNullOrEmpty(opts.ExpectedSid)
                        ? opts.ExpectedSid
                        : AppLifecycle.CurrentUserSid();
                    LaunchResult signalLaunch = AppLifecycle.LaunchElevatedWithHandoff(
                        Application.ExecutablePath,
                        Application.StartupPath,
                        0,
                        opts.SyncStartup,
                        expectedSid,
                        5000);
                    return signalLaunch.Status == LaunchStatus.Started ? 0 : 1;
                }
                return 0;
            }
        }

        string startupWarning = null;
        if (wantAdmin && !isElevated && !opts.ElevatedRelaunch)
        {
            LaunchResult result = AppLifecycle.LaunchElevatedWithHandoff(
                Application.ExecutablePath,
                Application.StartupPath,
                opts.WaitPid,
                opts.SyncStartup,
                AppLifecycle.CurrentUserSid(),
                5000);
            if (result.Status == LaunchStatus.Started) return 0;
            if (result.Status == LaunchStatus.Cancelled) return 1;
            startupWarning = result.ErrorMessage ?? "MotionWM could not open as administrator and started normally instead.";
        }
        else if (wantAdmin && !isElevated && opts.ElevatedRelaunch)
        {
            startupWarning = "MotionWM could not open as administrator and started normally instead.";
        }

        EventWaitHandle start = null;
        bool first = false;
        int maxAttempts = opts.WaitPid > 0 ? 50 : 1;
        try
        {
            for (int attempt = 0; attempt < maxAttempts; ++attempt)
            {
                EventWaitHandle candidate;
                try
                {
                    candidate = new EventWaitHandle(false, EventResetMode.AutoReset, AppLifecycle.StartSignal, out first);
                }
                catch (UnauthorizedAccessException)
                {
                    if (attempt + 1 < maxAttempts)
                    {
                        Thread.Sleep(100);
                        continue;
                    }
                    return 0;
                }
                if (first)
                {
                    start = candidate;
                    break;
                }
                if (attempt + 1 < maxAttempts)
                {
                    candidate.Dispose();
                    Thread.Sleep(100);
                    continue;
                }
                using (candidate) candidate.Set();
                return 0;
            }
            if (start == null) return 0;
            Application.EnableVisualStyles();
            using (var exit = new EventWaitHandle(false, EventResetMode.AutoReset, AppLifecycle.ExitSignal))
            using (var reloadSignal = new EventWaitHandle(false, EventResetMode.AutoReset, AppLifecycle.ReloadSignal))
            using (var context = new MotionWMTray(start, exit, reloadSignal, opts.SyncStartup, startupWarning))
                Application.Run(context);
        }
        catch (UnauthorizedAccessException)
        {
            return 0;
        }
        finally
        {
            if (start != null) start.Dispose();
        }
        return 0;
    }

    // Returns 0 if signaled, 2 if access denied (elevated tray), or -1 if not running.
    static int ReloadRunning()
    {
        EventWaitHandle signal;
        try
        {
            if (!EventWaitHandle.TryOpenExisting(AppLifecycle.ReloadSignal, out signal)) return -1;
            using (signal) signal.Set();
            return 0;
        }
        catch (UnauthorizedAccessException)
        {
            return AppLifecycle.ExitCodeAccessDenied;
        }
    }

    // The installer closes a running tray this way before it replaces the files.
    static int ExitRunning()
    {
        EventWaitHandle signal;
        try
        {
            if (!EventWaitHandle.TryOpenExisting(AppLifecycle.ExitSignal, out signal)) return 0;
            using (signal) signal.Set();
            for (int i = 0; i < 100; ++i)
            {
                if (!EventWaitHandle.TryOpenExisting(AppLifecycle.StartSignal, out signal)) return 0;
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

    MotionWMTray(EventWaitHandle start, EventWaitHandle exit, EventWaitHandle reloadSignal, bool syncStartup, string startupWarning)
    {
        this.syncStartup = syncStartup;
        this.startupWarning = startupWarning;
        lastAlwaysRunAsAdmin = AppLifecycle.ReadAlwaysRunAsAdmin(Config);
        rest.Tick += delegate { GiveMemoryBack(); };
        tiling.Click += delegate { if (session == null) StartSession(); else StopSession(false); };
        pause.Click += delegate { Command("pause"); };
        taskbar.Click += delegate { Command("taskbar"); };
        reload.Click += delegate { Command("reload"); };
        reloadApp.Click += delegate { ReloadApp(false); };
        menu.MenuItems.AddRange(new[] { tiling, pause, taskbar, reload, reloadApp });
        menu.MenuItems.Add("Settings...", delegate {
            try {
                string gpui = Path.Combine(Application.StartupPath, "motionwm-settings.exe");
                string exe = File.Exists(gpui) ? gpui : Path.Combine(Application.StartupPath, "MotionWMSettings.exe");
                Process.Start(exe, "--config \"" + Config + "\"");
            } catch (Exception ex) {
                ShowBalloon(5000, "Could not open settings", ex.Message, ToolTipIcon.Error, false);
            }
        });
        menu.MenuItems.Add("Edit config", EditConfig);
        installUpdate.Visible = false;
        installUpdate.Click += delegate { InstallUpdate(availableUpdate, false); };
        checkUpdates.Click += delegate { CheckForUpdates(true); };
        menu.MenuItems.Add(installUpdate);
        menu.MenuItems.Add(checkUpdates);
        menu.MenuItems.Add("-");
        RefreshUpdateMenu();
        var startup = menu.MenuItems.Add("Start with Windows", ToggleStartup);
        runAsAdmin.Click += ToggleRunAsAdmin;
        menu.MenuItems.Add(runAsAdmin);
        menu.Popup += delegate
        {
            startup.Checked = File.Exists(StartupLink) || IsStartupTaskEnabled();
            runAsAdmin.Checked = AppLifecycle.ReadAlwaysRunAsAdmin(Config);
            reloadApp.Enabled = !exiting && !reloading && tiling.Enabled && !IsInstallerAlive();
            rest.Start();
        };
        menu.MenuItems.Add("Exit", delegate { StopSession(true); });

        tray.Text = "MotionWM";
        tray.Icon = Icon.ExtractAssociatedIcon(Application.ExecutablePath) ?? SystemIcons.Application;
        tray.ContextMenu = menu;
        tray.BalloonTipClicked += delegate
        {
            if (updateBalloonShown && availableUpdate != null && updateOp == UpdateOp.Idle && !IsInstallerAlive() && !exiting && !reloading)
            {
                updateBalloonShown = false;
                InstallUpdate(availableUpdate, false);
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
            reloadWait = ThreadPool.RegisterWaitForSingleObject(reloadSignal,
                delegate { ui.Post(delegate { ReloadApp(false); }, null); }, null, Timeout.Infinite, false);
            tray.Visible = true;
            try { EnsureConfig(); }
            catch (Exception ex) { ShowBalloon(5000, "Could not create the configuration", ex.Message, ToolTipIcon.Error, false); }
            if ((this.syncStartup || AppLifecycle.ReadAlwaysRunAsAdmin(Config)) && AutoUpdater.IsElevated() && File.Exists(StartupLink))
            {
                try
                {
                    AppLifecycle.RegisterElevatedStartupTask(StartupTask, Application.ExecutablePath, Application.StartupPath, null);
                    File.Delete(StartupLink);
                }
                catch (Exception ex)
                {
                    ShowBalloon(5000, "MotionWM", "Could not update startup task: " + ex.Message, ToolTipIcon.Warning, false);
                }
            }
            else if (ReconcileDisabledAdminStartupTask(true))
            {
                dropElevationOnReload = true;
            }
            if (!String.IsNullOrEmpty(this.startupWarning))
                ShowBalloon(5000, "MotionWM", this.startupWarning, ToolTipIcon.Warning, false);
            StartSession();
            Task.Run(delegate { AutoUpdater.CleanupOldDownloads(); });
            updateTimer.Tick += OnUpdateTimerTick;
            updateTimer.Start();
        };
        Application.Idle += ready;
    }

    async void StartSession()
    {
        if (session != null || exiting || reloading) return;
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
        if (exiting || reloading)
        {
            if (exiting) ExitThread();
            return;
        }

        tiling.Text = "Start tiling";
        tiling.Enabled = true;
        pause.Enabled = taskbar.Enabled = reload.Enabled = false;
        tray.Text = "MotionWM - tiling stopped";
        string bareWin = WincastShortcut.ReadBareWinMessage(Config);
        if (!String.IsNullOrEmpty(bareWin))
        {
            try { shortcut = new WincastShortcut(bareWin); }
            catch (Exception ex) { ShowBalloon(5000, "Wincast shortcut unavailable", ex.Message, ToolTipIcon.Error, false); }
        }
        if (failure != null)
            ShowBalloon(5000, "MotionWM session failed", failure + "\n" + Config, ToolTipIcon.Error, false);
    }

    void OnUpdateTimerTick(object sender, EventArgs args)
    {
        if (exiting || reloading) return;
        if (deferredAutoUpdate != null)
        {
            if (updateOp == UpdateOp.Idle && !IsInstallerAlive())
            {
                if (!AutoUpdater.ReadCheckOnStartup(Config) || !AutoUpdater.ReadAutoInstall(Config))
                {
                    deferredAutoUpdate = null;
                    updateTimer.Interval = PeriodicUpdateCheckMs;
                    return;
                }
                if (!AutoUpdater.IsSettingsWindowOpen())
                {
                    UpdateInfo pending = deferredAutoUpdate;
                    deferredAutoUpdate = null;
                    updateTimer.Interval = PeriodicUpdateCheckMs;
                    if (AutoUpdater.CanAutoInstall(Application.StartupPath, pending))
                    {
                        autoInstallAttemptedTag = pending.Tag;
                        InstallUpdate(pending, true);
                        return;
                    }
                }
            }
            return;
        }
        updateTimer.Interval = PeriodicUpdateCheckMs;
        if (AutoUpdater.ReadCheckOnStartup(Config))
            CheckForUpdates(false);
    }

    void DeferAutoUpdate(UpdateInfo target)
    {
        deferredAutoUpdate = target;
        if (updateTimer.Interval != DeferredUpdateRetryMs)
            updateTimer.Interval = DeferredUpdateRetryMs;
        if (deferredNoticeTag != target.Tag)
        {
            deferredNoticeTag = target.Tag;
            ShowBalloon(5000, "MotionWM " + target.Tag + " is available",
                "Close MotionWM Settings to install automatically, or choose Install update in the tray menu.",
                ToolTipIcon.Info, true);
        }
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
        bool busy = exiting || reloading || updateOp != UpdateOp.Idle || installerRunning;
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
        if (exiting || reloading || updateOp != UpdateOp.Idle || IsInstallerAlive()) return;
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
        if (exiting || reloading || token.IsCancellationRequested || result == null) return;
        if (result.Status == UpdateCheckStatus.UpdateAvailable && result.Update != null)
        {
            UpdateInfo offered = result.Update;
            availableUpdate = offered;
            RefreshUpdateMenu();
            bool autoInstall = AutoUpdater.CanAutoInstall(Application.StartupPath, offered);
            if (!manual)
            {
                if (autoInstall && AutoUpdater.ReadAutoInstall(Config) && autoInstallAttemptedTag != offered.Tag)
                {
                    if (AutoUpdater.IsSettingsWindowOpen())
                    {
                        DeferAutoUpdate(offered);
                    }
                    else
                    {
                        deferredAutoUpdate = null;
                        autoInstallAttemptedTag = offered.Tag;
                        InstallUpdate(offered, true);
                    }
                }
                else if (lastNotifiedTag != offered.Tag)
                {
                    lastNotifiedTag = offered.Tag;
                    ShowBalloon(5000, "MotionWM " + offered.Tag + " is available",
                        autoInstall ? "Click here or choose Install update in the tray menu." : "Click here to open the release page.",
                        ToolTipIcon.Info, true);
                }
            }
            else
            {
                DialogResult answer = MessageBox.Show(
                    "MotionWM " + offered.Tag + " is available.\n\n" +
                    (autoInstall ? "Download, verify, and install it now?" : "Open the release page on GitHub?"),
                    "MotionWM Update", MessageBoxButtons.YesNo, MessageBoxIcon.Information);
                if (answer == DialogResult.Yes && !exiting && !reloading && updateOp == UpdateOp.Idle && !IsInstallerAlive())
                    InstallUpdate(offered, false);
            }
        }
        else if (result.Status == UpdateCheckStatus.UpToDate)
        {
            availableUpdate = null;
            if (deferredAutoUpdate != null)
            {
                deferredAutoUpdate = null;
                updateTimer.Interval = PeriodicUpdateCheckMs;
            }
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

    async void InstallUpdate(UpdateInfo target, bool automatic)
    {
        if (exiting || reloading || updateOp != UpdateOp.Idle || IsInstallerAlive() || target == null) return;
        updateBalloonShown = false;
        if (!automatic && deferredAutoUpdate != null)
        {
            deferredAutoUpdate = null;
            updateTimer.Interval = PeriodicUpdateCheckMs;
        }
        if (!AutoUpdater.CanAutoInstall(Application.StartupPath, target))
        {
            if (automatic) return;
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
        if (AutoUpdater.IsSettingsWindowOpen())
        {
            if (automatic)
            {
                autoInstallAttemptedTag = null;
                DeferAutoUpdate(target);
            }
            else
            {
                ShowBalloon(5000, "Cannot install update",
                    "Close the MotionWM settings window, then try again.", ToolTipIcon.Warning, false);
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
            ShowBalloon(5000,
                automatic ? "Updating MotionWM to " + target.Tag : "Downloading MotionWM " + target.Tag,
                "MotionWM will restart once the download is verified.", ToolTipIcon.Info, false);
            verified = await AutoUpdater.DownloadAndVerifyInstallerAsync(target, token);
            if (exiting || reloading || token.IsCancellationRequested)
            {
                verified.DeleteArtifacts();
                if (reloading && automatic && autoInstallAttemptedTag == target.Tag)
                    autoInstallAttemptedTag = null;
                return;
            }
            if (automatic && (!AutoUpdater.ReadCheckOnStartup(Config) || !AutoUpdater.ReadAutoInstall(Config)))
            {
                verified.DeleteArtifacts();
                if (autoInstallAttemptedTag == target.Tag)
                    autoInstallAttemptedTag = null;
                return;
            }
            if (AutoUpdater.IsSettingsWindowOpen())
            {
                verified.DeleteArtifacts();
                if (automatic)
                {
                    autoInstallAttemptedTag = null;
                    DeferAutoUpdate(target);
                }
                else
                {
                    ShowBalloon(5000, "Cannot install update",
                        "Close the MotionWM settings window, then try again.", ToolTipIcon.Warning, false);
                }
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
            if (reloading && automatic && autoInstallAttemptedTag == target.Tag)
                autoInstallAttemptedTag = null;
            if (!exiting && !reloading)
                ShowBalloon(5000, "Update failed", "The update download was cancelled.", ToolTipIcon.Error, false);
        }
        catch (Exception ex)
        {
            if (!launched && verified != null) verified.DeleteArtifacts();
            if (!exiting && !reloading)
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
        if (reloading && !quit) return;
        exiting |= quit;
        if (exiting)
        {
            CancelUpdates();
            RefreshUpdateMenu();
            ReconcileDisabledAdminStartupTask(false);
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

    async void ReloadApp(bool syncStartup)
    {
        if (exiting || reloading || !tiling.Enabled || IsInstallerAlive()) return;
        reloading = true;
        bool hadSession = session != null;
        tiling.Enabled = false;
        reloadApp.Enabled = false;
        pause.Enabled = taskbar.Enabled = reload.Enabled = false;
        CancelUpdates();
        RefreshUpdateMenu();

        if (session != null)
        {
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
                        lastError = ex;
                    }
                    if (stopping.IsCompleted) break;
                    int remaining = Math.Max(1, 5000 - (int)deadline.ElapsedMilliseconds);
                    await Task.WhenAny(stopping, Task.Delay(Math.Min(200, remaining)));
                }
                if (!stopping.IsCompleted)
                    throw lastError ?? new TimeoutException("MotionWM is still running. Retry Reload app.");
            }
            catch (Exception ex)
            {
                reloading = false;
                exiting = false;
                ResetUpdateCancellation();
                RefreshUpdateMenu();
                tiling.Enabled = true;
                reloadApp.Enabled = true;
                pause.Enabled = taskbar.Enabled = reload.Enabled = (session != null);
                ShowBalloon(5000, "Could not reload MotionWM", ex.Message, ToolTipIcon.Error, false);
                return;
            }

            // Wait for StartSession's continuation to clear session before relaunching.
            var clearDeadline = Stopwatch.StartNew();
            while (session != null && clearDeadline.ElapsedMilliseconds < 5000)
                await Task.Delay(50);
            if (session != null)
            {
                reloading = false;
                exiting = false;
                ResetUpdateCancellation();
                RefreshUpdateMenu();
                tiling.Enabled = true;
                reloadApp.Enabled = true;
                pause.Enabled = taskbar.Enabled = reload.Enabled = true;
                ShowBalloon(5000, "Could not reload MotionWM", "MotionWM is still shutting down. Retry Reload app.", ToolTipIcon.Error, false);
                return;
            }
        }

        if (exiting)
        {
            reloading = false;
            ExitThread();
            return;
        }

        bool wantAdmin = AppLifecycle.ReadAlwaysRunAsAdmin(Config);
        bool isElevated = AutoUpdater.IsElevated();
        bool reconciledDisabledTask = ReconcileDisabledAdminStartupTask(true);
        bool dropElevation = dropElevationOnReload || reconciledDisabledTask || (lastAlwaysRunAsAdmin && !wantAdmin);
        int pid;
        using (var self = Process.GetCurrentProcess())
            pid = self.Id;
        LaunchResult result;
        if (wantAdmin && !isElevated)
        {
            result = AppLifecycle.LaunchElevatedWithHandoff(
                Application.ExecutablePath,
                Application.StartupPath,
                pid,
                syncStartup,
                AppLifecycle.CurrentUserSid(),
                5000);
        }
        else
        {
            string relaunchArgs = AppLifecycle.BuildRelaunchArgs(pid, false, syncStartup);
            bool targetAdmin = wantAdmin || (isElevated && !dropElevation);
            result = AppLifecycle.LaunchTrayProcess(
                Application.ExecutablePath, Application.StartupPath, relaunchArgs, targetAdmin, isElevated);
        }
        if (result.Status == LaunchStatus.Started)
        {
            exiting = true;
            ExitThread();
            return;
        }

        reloading = false;
        ResetUpdateCancellation();
        RefreshUpdateMenu();
        tiling.Enabled = true;
        reloadApp.Enabled = true;
        if (hadSession)
        {
            StartSession();
        }
        else
        {
            tiling.Text = "Start tiling";
            pause.Enabled = taskbar.Enabled = reload.Enabled = false;
            tray.Text = "MotionWM - tiling stopped";
        }
        if (result.Status == LaunchStatus.Failed)
        {
            ShowBalloon(5000, "Could not reload MotionWM",
                result.ErrorMessage ?? "Failed to restart MotionWM.", ToolTipIcon.Error, false);
        }
        else
        {
            ShowBalloon(4000, "MotionWM", "Reload cancelled.", ToolTipIcon.Info, false);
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

    static void EnsureStartupLink()
    {
        Directory.CreateDirectory(Path.GetDirectoryName(StartupLink));
        if (File.Exists(StartMenuLink)) File.Copy(StartMenuLink, StartupLink);
        else CreateLink(StartupLink);
    }

    static void DowngradeStartupTaskToShortcut()
    {
        bool createdLink = !File.Exists(StartupLink);
        if (createdLink)
            EnsureStartupLink();
        try
        {
            SetStartupTaskEnabled(false);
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

    bool ReconcileDisabledAdminStartupTask(bool warnOnError)
    {
        if (!AutoUpdater.IsElevated() || AppLifecycle.ReadAlwaysRunAsAdmin(Config))
            return false;
        try
        {
            if (QueryStartupTaskState() != StartupTaskState.Enabled)
                return false;
            if (!lastAlwaysRunAsAdmin && !AppLifecycle.IsTrayManagedStartupTask(StartupTask))
                return false;
            DowngradeStartupTaskToShortcut();
            lastAlwaysRunAsAdmin = false;
            return true;
        }
        catch (Exception ex)
        {
            if (warnOnError)
                ShowBalloon(5000, "MotionWM", "Could not update startup task: " + ex.Message, ToolTipIcon.Warning, false);
            return false;
        }
    }

    void ToggleRunAsAdmin(object sender, EventArgs args)
    {
        if (exiting || reloading) return;
        try
        {
            EnsureConfig();
            bool current = AppLifecycle.ReadAlwaysRunAsAdmin(Config);
            bool next = !current;
            string enginePath = Path.Combine(Application.StartupPath, "motionwm.exe");
            bool linkExists = File.Exists(StartupLink);
            StartupTaskState taskState = QueryStartupTaskState();
            bool startupEnabled = linkExists || taskState == StartupTaskState.Enabled;
            bool isElevated = AutoUpdater.IsElevated();
            if (next)
            {
                AppLifecycle.WriteAlwaysRunAsAdmin(Config, true, enginePath);
                lastAlwaysRunAsAdmin = true;
                dropElevationOnReload = false;
                if (isElevated)
                {
                    if (startupEnabled)
                    {
                        AppLifecycle.RegisterElevatedStartupTask(StartupTask, Application.ExecutablePath, Application.StartupPath, null);
                        if (linkExists) File.Delete(StartupLink);
                    }
                }
                else
                {
                    DialogResult answer = MessageBox.Show(
                        "MotionWM will always open as administrator.\n\nReload MotionWM as administrator now?",
                        "MotionWM", MessageBoxButtons.YesNo, MessageBoxIcon.Question);
                    if (answer == DialogResult.Yes)
                        ReloadApp(startupEnabled);
                }
            }
            else
            {
                // Verify config is safely editable before touching the scheduled task.
                string existing = File.Exists(Config) ? File.ReadAllText(Config, System.Text.Encoding.UTF8) : "";
                AppLifecycle.SetAlwaysRunAsAdminText(existing, false);

                bool downgradedTask = false;
                if (startupEnabled && taskState == StartupTaskState.Enabled)
                {
                    DowngradeStartupTaskToShortcut();
                    downgradedTask = true;
                }

                try
                {
                    AppLifecycle.WriteAlwaysRunAsAdmin(Config, false, enginePath);
                }
                catch
                {
                    if (downgradedTask)
                    {
                        try { SetStartupTaskEnabled(true); }
                        catch (Exception) { }
                        if (!linkExists)
                        {
                            try { if (File.Exists(StartupLink)) File.Delete(StartupLink); }
                            catch (Exception) { }
                        }
                    }
                    throw;
                }
                lastAlwaysRunAsAdmin = false;
                dropElevationOnReload = isElevated;

                if (startupEnabled && taskState != StartupTaskState.Enabled && !linkExists)
                    EnsureStartupLink();

                if (isElevated)
                {
                    DialogResult answer = MessageBox.Show(
                        "MotionWM will no longer open as administrator.\n\nReload MotionWM without administrator privileges now?",
                        "MotionWM", MessageBoxButtons.YesNo, MessageBoxIcon.Question);
                    if (answer == DialogResult.Yes)
                        ReloadApp(false);
                }
            }
        }
        catch (Exception ex) { ShowBalloon(5000, "MotionWM", ex.Message, ToolTipIcon.Error, false); }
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
            else
            {
                bool wantAdmin = AppLifecycle.ReadAlwaysRunAsAdmin(Config);
                if (wantAdmin)
                {
                    if (AutoUpdater.IsElevated())
                    {
                        AppLifecycle.RegisterElevatedStartupTask(StartupTask, Application.ExecutablePath, Application.StartupPath, null);
                    }
                    else
                    {
                        string sid;
                        using (var identity = WindowsIdentity.GetCurrent())
                            sid = identity.User.Value;
                        LaunchResult res = AppLifecycle.RunElevatedStartupTaskInstall(
                            Application.ExecutablePath, Application.StartupPath, sid);
                        if (res.Status == LaunchStatus.Failed)
                            throw new InvalidOperationException(res.ErrorMessage ?? "Could not create elevated startup task.");
                        if (res.Status == LaunchStatus.Cancelled)
                            return;
                    }
                    if (File.Exists(StartupLink))
                        File.Delete(StartupLink);
                }
                else
                {
                    EnsureStartupLink();
                }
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
            if (reloadWait != null) reloadWait.Unregister(null);
            if (shortcut != null) shortcut.Dispose();
            updateTimer.Stop();
            updateTimer.Dispose();
            rest.Dispose();
            tray.Dispose();
            menu.Dispose();
        }
        base.Dispose(disposing);
    }
}
