using System;
using System.Collections.Generic;
using System.Drawing;
using System.IO;
using System.Linq;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Windows.Forms;

namespace MotionWM.Desktop
{
    /// The shortcuts of one style: what the engine does on its own, and what the user has changed.
    sealed class Shortcuts
    {
        internal sealed class Entry
        {
            public string Usual, Command, Text;
            /// Nothing if the user has taken its shortcut away.
            public string Keys;
        }

        const string None = "unbind", Common = "bindings";
        readonly Document document;
        readonly string own;
        public readonly List<Entry> Entries = new List<Entry>();

        public Shortcuts(Document document, string style)
        {
            this.document = document;
            own = style + "." + Common;
            using (var reader = new StreamReader(Assembly.GetExecutingAssembly().GetManifestResourceStream("shortcuts.txt")))
                for (string line = reader.ReadLine(); line != null; line = reader.ReadLine())
                {
                    if (line.Length == 0 || line[0] == '#') continue;
                    string[] part = line.Split(new[] { " | " }, StringSplitOptions.None);
                    if (part[0] == "both" || part[0].Split(',').Contains(style))
                        Entries.Add(new Entry { Usual = part[1], Command = part[2], Text = part[3] });
                }
            Read();
        }

        /// The same keys can be written in other ways, like "shift + win + left" or "Win+F01".
        internal static string Same(string keys)
        {
            string[] part = keys.ToLowerInvariant().Split('+').Select(p => p.Trim()).ToArray();
            int last = part.Length - 1, number;
            if (part[last].StartsWith("f") && Int32.TryParse(part[last].Substring(1), out number)) part[last] = "f" + number;
            return String.Join("+", part.Take(last).OrderBy(p => p).Concat(new[] { part[last] }));
        }

        void Read()
        {
            var taken = new HashSet<string>();
            foreach (var entry in Entries)
            {
                bool keeps = Does(entry.Usual) == entry.Command;
                entry.Keys = keeps ? entry.Usual : null;
                if (keeps) taken.Add(Same(entry.Usual));
            }
            var others = document.Names(own).Concat(document.Names(Common)).ToList();
            foreach (var entry in Entries.Where(e => e.Keys == null))
            {
                entry.Keys = others.FirstOrDefault(k => !taken.Contains(Same(k)) && Does(k) == entry.Command);
                if (entry.Keys != null) taken.Add(Same(entry.Keys));
            }
        }

        string Does(string keys)
        {
            string command = document.Get(own, keys, null);
            return command == null ? Before(keys) : command == None ? null : command;
        }

        /// What the keys do if this style has nothing of its own for them.
        string Before(string keys)
        {
            string command = document.Get(Common, keys, null);
            if (command != null) return command == None ? null : command;
            var entry = Entries.FirstOrDefault(e => Same(e.Usual) == Same(keys));
            return entry == null ? null : entry.Command;
        }

        Entry With(string keys)
        {
            return Entries.FirstOrDefault(e => e.Keys != null && Same(e.Keys) == Same(keys));
        }

        /// Gives other keys to an entry, or none. Returns what has lost them by that: another entry, or a
        /// command that the user has written into the file.
        public string Give(Entry entry, string keys)
        {
            var touched = new[] { entry.Keys, keys };
            var loser = keys == null ? null : With(keys);
            string lost = keys == null || loser == entry ? null : loser != null ? loser.Text : Does(keys);
            if (loser != null) loser.Keys = null;
            entry.Keys = keys;
            foreach (string k in touched.Where(k => k != null))
            {
                var now = With(k);
                string command = now == null ? null : now.Command;
                if (command == Before(k)) document.Remove(own, k);
                else document.Set(own, k, Document.Quote(command ?? None));
            }
            return lost;
        }

        /// Everything else that the user has in the list of this style stays, like a shortcut that
        /// starts an app.
        public void Reset()
        {
            foreach (string k in document.Names(own))
            {
                string command = document.Get(own, k, "");
                if (command == None || Entries.Any(e => e.Command == command)) document.Remove(own, k);
            }
            Read();
        }
    }

    /// Shows a shortcut. After a click, it takes the keys that the user presses next.
    sealed class KeyField : Button
    {
        const int KeyboardHook = 13, KeyDown_ = 0x100, SystemKeyDown = 0x104;
        const int Escape = 0x1B, Back = 0x08, Delete = 0x2E, Tab = 0x09, LeftWin = 0x5B, RightWin = 0x5C;
        delegate IntPtr Hook(int code, IntPtr message, IntPtr data);
        [DllImport("user32.dll")] static extern IntPtr SetWindowsHookEx(int kind, Hook callback, IntPtr module, uint thread);
        [DllImport("user32.dll")] static extern bool UnhookWindowsHookEx(IntPtr hook);
        [DllImport("user32.dll")] static extern IntPtr CallNextHookEx(IntPtr hook, int code, IntPtr message, IntPtr data);
        [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
        [DllImport("kernel32.dll", CharSet = CharSet.Unicode)] static extern IntPtr GetModuleHandle(string name);

        readonly HashSet<int> held = new HashSet<int>();
        readonly Hook callback;
        /// Ctrl + Alt + Del and the lock screen take the keyboard away, and the field does not lose the focus by
        /// that. Nobody hears then which keys come up.
        readonly Timer watch = new Timer { Interval = 100 };
        IntPtr hook;
        bool listens;
        string keys;
        Color[] colors;
        /// Its background while it listens.
        public Color Active;
        /// The user has chosen these keys, or none.
        public event Action<string> Chosen;

        public KeyField()
        {
            callback = OnKey;
            watch.Tick += delegate
            {
                if (TopLevelControl != null && GetForegroundWindow() == TopLevelControl.Handle) return;
                Stop();
                Release();
            };
        }

        public string Shown
        {
            get { return keys; }
            set { keys = value; Text = value == null ? "None" : value.Replace("+", " + "); }
        }

        internal bool Listens { get { return listens; } }

        protected override void OnClick(EventArgs e)
        {
            base.OnClick(e);
            Listen();
            // This hook is newer than the one of MotionWM. So it comes first, and nothing else
            // happens on the desktop meanwhile.
            if (hook == IntPtr.Zero) hook = SetWindowsHookEx(KeyboardHook, callback, GetModuleHandle(null), 0);
            watch.Start();
        }

        internal void Listen()
        {
            if (listens) return;
            listens = true;
            Text = "Press the keys";
            colors = new[] { BackColor, ForeColor };
            BackColor = Active;
            ForeColor = Color.White;
        }

        void Rest()
        {
            listens = false;
            BackColor = colors[0];
            ForeColor = colors[1];
        }

        protected override void OnLostFocus(EventArgs e)
        {
            base.OnLostFocus(e);
            Stop();
            Release();
        }

        protected override void Dispose(bool disposing)
        {
            Release();
            if (disposing) watch.Dispose();
            base.Dispose(disposing);
        }

        void Stop()
        {
            if (!listens) return;
            Rest();
            Shown = keys;
        }

        void Release()
        {
            held.Clear();
            watch.Stop();
            if (hook == IntPtr.Zero) return;
            UnhookWindowsHookEx(hook);
            hook = IntPtr.Zero;
        }

        IntPtr OnKey(int code, IntPtr message, IntPtr data)
        {
            if (code >= 0)
            {
                bool down = message.ToInt64() == KeyDown_ || message.ToInt64() == SystemKeyDown;
                if (Press(Marshal.ReadInt32(data), down)) return new IntPtr(1);
            }
            return CallNextHookEx(IntPtr.Zero, code, message, data);
        }

        /// Whether this key is for the field. Then nobody else hears of it, also not of its release.
        internal bool Press(int key, bool down)
        {
            if (!down)
            {
                bool ours = held.Remove(key);
                if (!listens && held.Count == 0) Release();
                return ours;
            }
            // MotionWM leaves the right Win key to Windows.
            if (!listens || key == RightWin) return held.Contains(key);
            held.Add(key);
            if (Modifier(key) != null) return true;
            string[] order = { "Win", "Ctrl", "Alt", "Shift" };
            var with = order.Where(m => held.Any(k => Modifier(k) == m)).ToArray();
            // No shortcut has Escape, so it always ends this.
            if (key == Escape) Stop();
            else if (with.Length == 0 && (key == Back || key == Delete)) Choose(null);
            else if (with.All(m => m == "Shift")) Text = "With Win, Ctrl or Alt";
            else if (NameOf(key) == null || with.Contains("Alt") && (key == Tab || with.Length == 2 && with[1] == "Shift" && key == 'Q'))
                Text = "Not these keys";
            else Choose(String.Join("+", with.Concat(new[] { NameOf(key) })));
            return true;
        }

        void Choose(string next)
        {
            Rest();
            Shown = next;
            if (Chosen != null) Chosen(next);
        }

        static string Modifier(int key)
        {
            switch (key)
            {
                case LeftWin: return "Win";
                case 0x10: case 0xA0: case 0xA1: return "Shift";
                case 0x11: case 0xA2: case 0xA3: return "Ctrl";
                case 0x12: case 0xA4: case 0xA5: return "Alt";
                default: return null;
            }
        }

        /// The names that the engine knows.
        static string NameOf(int key)
        {
            switch (key)
            {
                case 0x25: return "Left";
                case 0x26: return "Up";
                case 0x27: return "Right";
                case 0x28: return "Down";
                case 0x21: return "PageUp";
                case 0x22: return "PageDown";
                case 0x23: return "End";
                case 0x24: return "Home";
                case 0x2D: return "Insert";
                case 0x2E: return "Delete";
                case 0x0D: return "Enter";
                case 0x20: return "Space";
                case Tab: return "Tab";
                case Back: return "Backspace";
                case 0xBA: return "Semicolon";
                case 0xBC: return "Comma";
                case 0xBE: return "Period";
                case 0xBF: return "Slash";
                case 0xC0: return "Grave";
                case 0xDB: return "[";
                case 0xDC: return "Backslash";
                case 0xDD: return "]";
                case 0xDE: return "Quote";
                case 0xBD: return "Minus";
                case 0xBB: return "Plus";
            }
            if (key >= 0x60 && key <= 0x69) return "Numpad" + (key - 0x60);
            if (key >= '0' && key <= '9' || key >= 'A' && key <= 'Z') return ((char)key).ToString();
            return key >= 0x70 && key <= 0x87 ? "F" + (key - 0x6F) : null;
        }
    }
}
