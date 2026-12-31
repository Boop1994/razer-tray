// razer-tray installer helper - windowless utility actions that the NSIS
// installer cannot do natively (registry / file ACLs, process management,
// hidden service restart, locating DeviceSelector.exe).
//
// Compiled with:  csc /target:winexe  (so it never shows a console window).
//
// Every action that needs to communicate a yes/no answer back to the NSIS
// script manages a marker file (%TEMP%\rt-marker) instead of relying on exit
// codes, because NSIS 2.x exit-code plumbing is awkward. The script simply
// checks whether the marker file exists after each call.
using System;
using System.Diagnostics;
using System.IO;
using System.Security.AccessControl;
using System.Security.Principal;
using Microsoft.Win32;

namespace RtHelper
{
    static class Program
    {
        const string MarkerName = "rt-marker";

        static int Main(string[] args)
        {
            try
            {
                if (args.Length < 1) return 2;
                string action = args[0];
                if (action == "kill-tray") return KillTray();
                if (action == "set-cfg") return SetCfg(args);
                if (action == "path-exists") return PathExists(args);
                if (action == "acl-config") return AclConfig(args);
                if (action == "acl-registry") return AclRegistry(args);
                if (action == "reload-key") return ReloadKey();
                if (action == "launch-ds") return LaunchDeviceSelector(args);
                if (action == "restart-audio") return RestartAudio();
                return 2;
            }
            catch
            {
                return 1;
            }
        }

        static string MarkerPath()
        {
            return Path.Combine(Path.GetTempPath(), MarkerName);
        }

        // The user the installer is running as. Under normal UAC elevation this
        // is the logged-in user, fully qualified (machine\user) so NTAccount
        // resolves unambiguously. NSIS 2.x has no $USERNAME variable, so the
        // helper determines it itself instead of being passed a username.
        static string CurrentUser()
        {
            return WindowsIdentity.GetCurrent().Name;
        }

        static void SetMarker(bool on)
        {
            try
            {
                if (on) File.WriteAllText(MarkerPath(), "1");
                else if (File.Exists(MarkerPath())) File.Delete(MarkerPath());
            }
            catch { }
        }

        // Stop any running tray instance so its exe file is not locked when
        // the installer overwrites it.
        static int KillTray()
        {
            try
            {
                Process[] procs = Process.GetProcessesByName("razer-tray");
                for (int i = 0; i < procs.Length; i++)
                {
                    try { procs[i].Kill(); } catch { }
                }
                return 0;
            }
            catch { return 1; }
        }

        // path-exists <path> : sets the marker file if the path exists.
        static int PathExists(string[] args)
        {
            if (args.Length < 2) return 2;
            bool exists = Directory.Exists(args[1]) || File.Exists(args[1]);
            SetMarker(exists);
            return 0;
        }

        // set-cfg <key> <value> : set a single key in the user's config.toml
        // (the installer's "GUI vs tray-only" choice). Creates the file and
        // folder when absent; edits the line in place when present so every
        // other key (and its comment) survives.
        static int SetCfg(string[] args)
        {
            if (args.Length < 3) return 2;
            try
            {
                string dir = Path.Combine(
                    Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData),
                    "razer-tray");
                Directory.CreateDirectory(dir);
                string path = Path.Combine(dir, "config.toml");
                string line = args[1] + " = " + args[2];
                string[] lines = File.Exists(path) ? File.ReadAllLines(path) : new string[0];
                string prefix = args[1] + " ";
                string prefixEq = args[1] + "=";
                bool found = false;
                for (int i = 0; i < lines.Length; i++)
                {
                    string t = lines[i].TrimStart();
                    if (t.StartsWith(prefix) || t.StartsWith(prefixEq))
                    {
                        lines[i] = line;
                        found = true;
                    }
                }
                if (found)
                {
                    File.WriteAllLines(path, lines);
                }
                else
                {
                    using (StreamWriter w = new StreamWriter(path, true))
                    {
                        if (lines.Length > 0) w.WriteLine();
                        w.WriteLine(line);
                    }
                }
                return 0;
            }
            catch { return 1; }
        }

        // acl-config <dir> : give the current user Modify on the Equalizer APO
        // config folder (inheritable) so the tray app can rewrite preset.txt.
        static int AclConfig(string[] args)
        {
            if (args.Length < 2) return 2;
            try
            {
                DirectoryInfo d = new DirectoryInfo(args[1]);
                DirectorySecurity sec = d.GetAccessControl();
                NTAccount account = new NTAccount(CurrentUser());
                FileSystemAccessRule rule = new FileSystemAccessRule(
                    account,
                    FileSystemRights.Modify,
                    InheritanceFlags.ContainerInherit | InheritanceFlags.ObjectInherit,
                    PropagationFlags.None,
                    AccessControlType.Allow);
                sec.SetAccessRule(rule);
                d.SetAccessControl(sec);
                return 0;
            }
            catch { return 1; }
        }

        // reload-key : create HKLM\SOFTWARE\RazerTray\Equalizer and make sure
        // the Reload DWORD exists. Done from this (64-bit) helper rather than
        // the 32-bit installer, whose HKLM writes would be redirected into
        // WOW6432Node - a view neither the 64-bit tray app nor audiodg.exe
        // (Equalizer APO) watches.
        static int ReloadKey()
        {
            try
            {
                RegistryKey key = Registry.LocalMachine.CreateSubKey(@"SOFTWARE\RazerTray\Equalizer");
                if (key == null) return 1;
                if (key.GetValue("Reload") == null)
                {
                    key.SetValue("Reload", 0, RegistryValueKind.DWord);
                }
                key.Close();
                return 0;
            }
            catch { return 1; }
        }

        // acl-registry : give the current user permission to bump the reload
        // counter under HKLM\SOFTWARE\RazerTray\Equalizer. Equalizer APO runs
        // inside audiodg.exe (a Session 0 service), which cannot see the
        // user's HKCU, so the watch key lives in HKLM and needs an explicit
        // ACL for the interactive user.
        static int AclRegistry(string[] args)
        {
            if (args.Length < 1) return 2;
            try
            {
                RegistryKey key = Registry.LocalMachine.OpenSubKey(
                    @"SOFTWARE\RazerTray\Equalizer", true);
                if (key == null) return 1;
                RegistrySecurity sec = key.GetAccessControl();
                NTAccount account = new NTAccount(CurrentUser());
                RegistryRights rights =
                    RegistryRights.QueryValues | RegistryRights.ReadKey | RegistryRights.SetValue;
                RegistryAccessRule rule = new RegistryAccessRule(
                    account, rights, AccessControlType.Allow);
                sec.SetAccessRule(rule);
                key.SetAccessControl(sec);
                key.Close();
                return 0;
            }
            catch { return 1; }
        }

        // launch-ds <root> : recursively find DeviceSelector.exe under the
        // Equalizer APO folder and launch it. Sets the marker if it was found
        // and started.
        static int LaunchDeviceSelector(string[] args)
        {
            if (args.Length < 2) return 2;
            try
            {
                string[] hits = Directory.GetFiles(args[1], "DeviceSelector.exe",
                    SearchOption.AllDirectories);
                if (hits.Length == 0)
                {
                    SetMarker(false);
                    return 1;
                }
                ProcessStartInfo psi = new ProcessStartInfo(hits[0]);
                psi.UseShellExecute = true;
                Process.Start(psi);
                SetMarker(true);
                return 0;
            }
            catch
            {
                SetMarker(false);
                return 1;
            }
        }

        // restart-audio : bounce the Windows audio service so a freshly
        // attached Equalizer APO is picked up by existing playback streams.
        static int RestartAudio()
        {
            try
            {
                RunHidden("net.exe", "stop audiosrv /y");
                RunHidden("net.exe", "start audiosrv");
                return 0;
            }
            catch { return 1; }
        }

        static void RunHidden(string exe, string arguments)
        {
            ProcessStartInfo psi = new ProcessStartInfo(exe, arguments);
            psi.UseShellExecute = false;
            psi.CreateNoWindow = true;
            psi.WindowStyle = ProcessWindowStyle.Hidden;
            Process p = Process.Start(psi);
            if (p != null) p.WaitForExit();
        }
    }
}