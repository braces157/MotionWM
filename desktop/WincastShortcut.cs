using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Security.AccessControl;
using System.Threading;

// The tray only needs the state of one gesture while the engine is stopped.
sealed class WinTap
{
    public const int LeftWin = 0x5B;
    enum State { Up, Bare, Chord }
    State state;
    public bool Held { get { return state != State.Up; } }

    public bool ReleaseIsTap(int key, bool down, bool eligible)
    {
        if (key != LeftWin)
        {
            if (Held) state = State.Chord;
            return false;
        }
        if (down)
        {
            if (!Held || !eligible) state = eligible ? State.Bare : State.Chord;
            return false;
        }
        bool tap = state == State.Bare && eligible;
        state = State.Up;
        return tap;
    }
}

sealed class WincastShortcut : IDisposable
{
    const int KeyboardHook = 13, Injected = 0x10, KeyUp = 0x80;
    const uint InputKeyboard = 1, Extended = 1, Release = 2;
    const ushort MaskKey = 0xE8;
    static readonly IntPtr ReleaseTag = new IntPtr(0x4D575755);
    readonly Hook callback;
    readonly IntPtr hook;
    readonly uint toggle;
    readonly WinTap gesture = new WinTap();
    readonly HashSet<int> heldKeys = new HashSet<int>();

    public WincastShortcut()
    {
        toggle = RegisterWindowMessage("Wincast_Toggle");
        if (toggle == 0) throw new Win32Exception();
        callback = OnKey;
        hook = SetWindowsHookEx(KeyboardHook, callback, GetModuleHandle(null), 0);
        if (hook == IntPtr.Zero) throw new Win32Exception();
    }

    public void Dispose()
    {
        UnhookWindowsHookEx(hook);
        GC.KeepAlive(callback);
    }

    static bool EngineRunning()
    {
        Mutex engine;
        try
        {
            if (!Mutex.TryOpenExisting(@"Local\MotionWM_SingleInstance_V1", MutexRights.Synchronize, out engine))
                return false;
            engine.Dispose();
            return true;
        }
        catch (UnauthorizedAccessException) { return true; }
    }

    static bool NoModifiers()
    {
        return GetAsyncKeyState(0x10) >= 0 && GetAsyncKeyState(0x11) >= 0
            && GetAsyncKeyState(0x12) >= 0 && GetAsyncKeyState(0x5C) >= 0;
    }

    bool NoOtherKeysHeld()
    {
        if (heldKeys.Count == 0) return true;
        heldKeys.RemoveWhere(k => GetAsyncKeyState(k) >= 0);
        return heldKeys.Count == 0;
    }

    IntPtr OnKey(int code, IntPtr message, IntPtr data)
    {
        if (code >= 0)
        {
            int key = Marshal.ReadInt32(data);
            int flags = Marshal.ReadInt32(data, 8);
            bool down = (flags & KeyUp) == 0;
            if ((flags & Injected) != 0)
            {
                if (key == WinTap.LeftWin && !down && gesture.Held
                    && Marshal.ReadIntPtr(data, 16) == ReleaseTag)
                    return new IntPtr(1);
            }
            else
            {
                if (key != WinTap.LeftWin)
                {
                    if (down) heldKeys.Add(key);
                    else heldKeys.Remove(key);
                }
                if (key == WinTap.LeftWin || gesture.Held)
                {
                    bool eligible = key == WinTap.LeftWin && NoModifiers() && NoOtherKeysHeld() && !EngineRunning();
                    if (gesture.ReleaseIsTap(key, down, eligible) && Toggle())
                        return new IntPtr(1);
                }
            }
        }
        return CallNextHookEx(IntPtr.Zero, code, message, data);
    }

    bool Toggle()
    {
        IntPtr receiver = FindWindowEx(new IntPtr(-3), IntPtr.Zero, "WincastMessageWindow", "Wincast");
        if (receiver == IntPtr.Zero || !PostMessage(receiver, toggle, IntPtr.Zero, IntPtr.Zero))
            return false;

        // Match the engine's Start mask. Pass through the physical release unless
        // Windows accepted the entire sequence, including the replacement release.
        var inputs = new[] {
            new Input { Type = InputKeyboard, Key = MaskKey },
            new Input { Type = InputKeyboard, Key = MaskKey, Flags = Release },
            new Input { Type = InputKeyboard, Key = WinTap.LeftWin, Scan = WinTap.LeftWin,
                Flags = Extended | Release, Extra = ReleaseTag }
        };
        int size = Marshal.SizeOf(typeof(Input));
        uint sent = SendInput(3, inputs, size);
        if (sent == 1) SendInput(1, new[] { inputs[1] }, size);
        return sent == 3;
    }

    // The x64 INPUT union includes space for MOUSEINPUT.
    [StructLayout(LayoutKind.Explicit, Size = 40)]
    struct Input
    {
        [FieldOffset(0)] public uint Type;
        [FieldOffset(8)] public ushort Key;
        [FieldOffset(10)] public ushort Scan;
        [FieldOffset(12)] public uint Flags;
        [FieldOffset(24)] public IntPtr Extra;
    }

    delegate IntPtr Hook(int code, IntPtr message, IntPtr data);
    [DllImport("kernel32", CharSet = CharSet.Unicode)] static extern IntPtr GetModuleHandle(string name);
    [DllImport("user32", CharSet = CharSet.Unicode, SetLastError = true)] static extern uint RegisterWindowMessage(string name);
    [DllImport("user32", CharSet = CharSet.Unicode, SetLastError = true)] static extern IntPtr SetWindowsHookEx(int id, Hook callback, IntPtr module, uint thread);
    [DllImport("user32")] static extern bool UnhookWindowsHookEx(IntPtr hook);
    [DllImport("user32")] static extern IntPtr CallNextHookEx(IntPtr hook, int code, IntPtr msg, IntPtr data);
    [DllImport("user32")] static extern short GetAsyncKeyState(int key);
    [DllImport("user32", CharSet = CharSet.Unicode)] static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string className, string title);
    [DllImport("user32", CharSet = CharSet.Unicode)] static extern bool PostMessage(IntPtr hwnd, uint msg, IntPtr w, IntPtr l);
    [DllImport("user32")] static extern uint SendInput(uint count, Input[] inputs, int size);
}
