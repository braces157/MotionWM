using System;
using System.ComponentModel;
using System.Diagnostics;
using System.IO;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Security.Principal;

namespace MotionWM.Desktop
{
    static class Startup
    {
        const int ErrFileNotFound = unchecked((int)0x80070002);
        const int ErrPathNotFound = unchecked((int)0x80070003);
        const int ErrAccessDenied = unchecked((int)0x80070005);
        const int ErrorCancelled = 1223;

        enum StartupTaskState { Missing, Disabled, Enabled }

        static readonly string StartMenuLink = Path.Combine(
            Environment.GetFolderPath(Environment.SpecialFolder.Programs), "MotionWM.lnk");
        static readonly string StartupLink = Path.Combine(
            Environment.GetFolderPath(Environment.SpecialFolder.Startup,
                Environment.SpecialFolderOption.DoNotVerify), "MotionWM.lnk");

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
                if (File.Exists(StartupLink)) return true;
                return QueryStartupTaskState() == StartupTaskState.Enabled;
            }
            catch (Exception)
            {
                return false;
            }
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
