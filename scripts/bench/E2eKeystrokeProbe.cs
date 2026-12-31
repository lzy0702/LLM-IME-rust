// Standalone black-box Win32 EDIT host for Layer 1 end-to-end keystroke latency.
// Zero intrusion: runs against an unmodified Release LlmIme.dll using in-process
// QueryPerformanceCounter, x64 SendInput, EN_CHANGE, SetWinEventHook (IME events),
// and optional DwmFlush() presentation sync.
// PURE ASCII ONLY.
using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

namespace LlmImeBench
{
    internal static class Native
    {
        public const uint WS_OVERLAPPEDWINDOW = 0x00CF0000;
        public const uint WS_VISIBLE = 0x10000000;
        public const uint WS_CHILD = 0x40000000;
        public const uint ES_MULTILINE = 0x0004;
        public const uint ES_AUTOVSCROLL = 0x0040;
        public const uint WM_COMMAND = 0x0111;
        public const uint WM_DESTROY = 0x0002;
        public const uint EN_CHANGE = 0x0300;
        public const uint PM_REMOVE = 0x0001;
        public const uint INPUT_KEYBOARD = 1;
        public const uint KEYEVENTF_KEYUP = 0x0002;
        public const uint WINEVENT_OUTOFCONTEXT = 0x0000;
        public const uint EVENT_OBJECT_IME_SHOW = 0x8027;
        public const uint EVENT_OBJECT_IME_HIDE = 0x8028;
        public const uint EVENT_OBJECT_IME_CHANGE = 0x8029;
        public const ushort VK_SPACE = 0x20;
        public const ushort VK_ESCAPE = 0x1B;
        public const ushort VK_RETURN = 0x0D;
        public const int EDIT_ID = 1001;

        public delegate IntPtr WndProc(IntPtr hWnd, uint msg, IntPtr wParam, IntPtr lParam);
        public delegate void WinEventDelegate(
            IntPtr hWinEventHook,
            uint eventType,
            IntPtr hwnd,
            int idObject,
            int idChild,
            uint dwEventThread,
            uint dwmsEventTime);

        [StructLayout(LayoutKind.Sequential)]
        public struct WNDCLASSEX
        {
            public uint cbSize;
            public uint style;
            public WndProc lpfnWndProc;
            public int cbClsExtra;
            public int cbWndExtra;
            public IntPtr hInstance;
            public IntPtr hIcon;
            public IntPtr hCursor;
            public IntPtr hbrBackground;
            [MarshalAs(UnmanagedType.LPWStr)] public string lpszMenuName;
            [MarshalAs(UnmanagedType.LPWStr)] public string lpszClassName;
            public IntPtr hIconSm;
        }

        [StructLayout(LayoutKind.Sequential)]
        public struct MSG
        {
            public IntPtr hwnd;
            public uint message;
            public IntPtr wParam;
            public IntPtr lParam;
            public uint time;
            public int ptX;
            public int ptY;
        }

        // Standard x64 40-byte INPUT structure layout for SendInput.
        [StructLayout(LayoutKind.Explicit, Size = 40)]
        public struct INPUT
        {
            [FieldOffset(0)] public uint type;
            [FieldOffset(8)] public KEYBDINPUT ki;
        }

        [StructLayout(LayoutKind.Sequential)]
        public struct KEYBDINPUT
        {
            public ushort wVk;
            public ushort wScan;
            public uint dwFlags;
            public uint time;
            public IntPtr dwExtraInfo;
        }

        [DllImport("kernel32.dll")]
        public static extern bool QueryPerformanceCounter(out long lpPerformanceCount);

        [DllImport("kernel32.dll")]
        public static extern bool QueryPerformanceFrequency(out long lpFrequency);

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode)]
        public static extern IntPtr GetModuleHandle(string lpModuleName);

        [DllImport("user32.dll", CharSet = CharSet.Unicode)]
        public static extern ushort RegisterClassEx(ref WNDCLASSEX lpwcx);

        [DllImport("user32.dll", CharSet = CharSet.Unicode)]
        public static extern IntPtr CreateWindowEx(
            uint dwExStyle,
            string lpClassName,
            string lpWindowName,
            uint dwStyle,
            int x,
            int y,
            int nWidth,
            int nHeight,
            IntPtr hWndParent,
            IntPtr hMenu,
            IntPtr hInstance,
            IntPtr lpParam);

        [DllImport("user32.dll")]
        public static extern IntPtr DefWindowProc(IntPtr hWnd, uint uMsg, IntPtr wParam, IntPtr lParam);

        [DllImport("user32.dll")]
        public static extern bool DestroyWindow(IntPtr hWnd);

        [DllImport("user32.dll")]
        public static extern bool SetForegroundWindow(IntPtr hWnd);

        [DllImport("user32.dll")]
        public static extern IntPtr SetFocus(IntPtr hWnd);

        [DllImport("user32.dll")]
        public static extern bool PeekMessage(out MSG lpMsg, IntPtr hWnd, uint min, uint max, uint remove);

        [DllImport("user32.dll")]
        public static extern bool TranslateMessage(ref MSG lpMsg);

        [DllImport("user32.dll")]
        public static extern IntPtr DispatchMessage(ref MSG lpMsg);

        [DllImport("user32.dll", SetLastError = true)]
        public static extern uint SendInput(uint nInputs, INPUT[] pInputs, int cbSize);

        [DllImport("user32.dll")]
        public static extern IntPtr SetWinEventHook(
            uint eventMin,
            uint eventMax,
            IntPtr hmodWinEventProc,
            WinEventDelegate lpfnWinEventProc,
            uint idProcess,
            uint idThread,
            uint dwFlags);

        [DllImport("user32.dll")]
        public static extern bool UnhookWinEvent(IntPtr hWinEventHook);

        [DllImport("user32.dll", CharSet = CharSet.Unicode)]
        public static extern int GetWindowTextLength(IntPtr hWnd);

        [DllImport("user32.dll", CharSet = CharSet.Unicode)]
        public static extern int GetWindowText(IntPtr hWnd, StringBuilder lpString, int nMaxCount);

        [DllImport("user32.dll", CharSet = CharSet.Unicode)]
        public static extern bool SetWindowText(IntPtr hWnd, string lpString);

        [DllImport("dwmapi.dll")]
        public static extern int DwmFlush();
    }

    public static class E2eKeystrokeProbe
    {
        private static long _qpcFreq;
        private static long _lastPreeditQpc;
        private static long _lastImeShowQpc;
        private static long _lastImeChangeQpc;
        private static long _lastImeHideQpc;
        private static IntPtr _editHwnd = IntPtr.Zero;
        private static Native.WndProc _wndProcKeepAlive;
        private static Native.WinEventDelegate _eventProcKeepAlive;

        private static long QpcNow()
        {
            long v;
            Native.QueryPerformanceCounter(out v);
            return v;
        }

        private static double QpcDiffMs(long start, long end)
        {
            if (end <= start || _qpcFreq <= 0) return 0.0;
            return ((double)(end - start) * 1000.0) / (double)_qpcFreq;
        }

        private static IntPtr HostWndProc(IntPtr hWnd, uint msg, IntPtr wParam, IntPtr lParam)
        {
            if (msg == Native.WM_COMMAND)
            {
                int id = (int)((ulong)wParam & 0xFFFF);
                int code = (int)(((ulong)wParam >> 16) & 0xFFFF);
                if (id == Native.EDIT_ID && code == Native.EN_CHANGE)
                {
                    Volatile.Write(ref _lastPreeditQpc, QpcNow());
                }
            }
            else if (msg == Native.WM_DESTROY)
            {
                return IntPtr.Zero;
            }
            return Native.DefWindowProc(hWnd, msg, wParam, lParam);
        }

        private static void OnWinEvent(
            IntPtr hWinEventHook,
            uint eventType,
            IntPtr hwnd,
            int idObject,
            int idChild,
            uint dwEventThread,
            uint dwmsEventTime)
        {
            long now = QpcNow();
            if (eventType == Native.EVENT_OBJECT_IME_SHOW)
            {
                Volatile.Write(ref _lastImeShowQpc, now);
            }
            else if (eventType == Native.EVENT_OBJECT_IME_CHANGE)
            {
                Volatile.Write(ref _lastImeChangeQpc, now);
            }
            else if (eventType == Native.EVENT_OBJECT_IME_HIDE)
            {
                Volatile.Write(ref _lastImeHideQpc, now);
            }
        }

        private static void PumpMessages()
        {
            Native.MSG msg;
            while (Native.PeekMessage(out msg, IntPtr.Zero, 0, 0, Native.PM_REMOVE))
            {
                Native.TranslateMessage(ref msg);
                Native.DispatchMessage(ref msg);
            }
        }

        private static void SendVk(ushort vk)
        {
            Native.INPUT[] inputs = new Native.INPUT[2];
            inputs[0].type = Native.INPUT_KEYBOARD;
            inputs[0].ki.wVk = vk;
            inputs[0].ki.dwFlags = 0;

            inputs[1].type = Native.INPUT_KEYBOARD;
            inputs[1].ki.wVk = vk;
            inputs[1].ki.dwFlags = Native.KEYEVENTF_KEYUP;

            Native.SendInput(2, inputs, Marshal.SizeOf(typeof(Native.INPUT)));
        }

        private static ushort CharToVk(char c)
        {
            char upper = char.ToUpperInvariant(c);
            if (upper >= 'A' && upper <= 'Z') return (ushort)upper;
            if (upper >= '0' && upper <= '9') return (ushort)upper;
            return Native.VK_SPACE;
        }

        private static string GetEditText()
        {
            int len = Native.GetWindowTextLength(_editHwnd);
            StringBuilder sb = new StringBuilder(Math.Max(16, len + 2));
            Native.GetWindowText(_editHwnd, sb, sb.Capacity);
            return sb.ToString();
        }

        private static double Percentile(List<double> values, double q)
        {
            if (values.Count == 0) return 0.0;
            List<double> sorted = new List<double>(values);
            sorted.Sort();
            int rank = (int)Math.Ceiling((q / 100.0) * sorted.Count) - 1;
            if (rank < 0) rank = 0;
            if (rank >= sorted.Count) rank = sorted.Count - 1;
            return sorted[rank];
        }

        private static string FormatArray(List<double> vals)
        {
            StringBuilder sb = new StringBuilder();
            sb.Append('[');
            for (int i = 0; i < vals.Count; i++)
            {
                if (i > 0) sb.Append(',');
                sb.Append(vals[i].ToString("F2", CultureInfo.InvariantCulture));
            }
            sb.Append(']');
            return sb.ToString();
        }

        private static string BuildSummary(string name, List<double> vals)
        {
            return "\"" + name + "\":{" +
                "\"count\":" + vals.Count + "," +
                "\"p50\":" + Percentile(vals, 50).ToString("F2", CultureInfo.InvariantCulture) + "," +
                "\"p95\":" + Percentile(vals, 95).ToString("F2", CultureInfo.InvariantCulture) + "," +
                "\"p99\":" + Percentile(vals, 99).ToString("F2", CultureInfo.InvariantCulture) + "," +
                "\"max\":" + Percentile(vals, 100).ToString("F2", CultureInfo.InvariantCulture) + "," +
                "\"samplesMs\":" + FormatArray(vals) +
                "}";
        }

        private static bool WaitFor(Func<bool> predicate, int timeoutMs)
        {
            long start = QpcNow();
            while (QpcDiffMs(start, QpcNow()) < timeoutMs)
            {
                PumpMessages();
                if (predicate()) return true;
                Thread.Sleep(1);
            }
            return false;
        }

        public static int Main(string[] args)
        {
            string keys = "nihao";
            int rounds = 5;
            int intervalMs = 150;
            int burstIntervalMs = 70;
            bool measureDwm = false;
            string outPath = "";

            for (int i = 0; i < args.Length; i++)
            {
                string a = args[i];
                if (a == "--keys" && i + 1 < args.Length) keys = args[++i];
                else if (a == "--rounds" && i + 1 < args.Length) rounds = int.Parse(args[++i], CultureInfo.InvariantCulture);
                else if (a == "--interval-ms" && i + 1 < args.Length) intervalMs = int.Parse(args[++i], CultureInfo.InvariantCulture);
                else if (a == "--burst-interval-ms" && i + 1 < args.Length) burstIntervalMs = int.Parse(args[++i], CultureInfo.InvariantCulture);
                else if (a == "--measure-dwm") measureDwm = true;
                else if (a == "--out" && i + 1 < args.Length) outPath = args[++i];
            }

            Native.QueryPerformanceFrequency(out _qpcFreq);
            IntPtr hInst = Native.GetModuleHandle(null);
            _wndProcKeepAlive = HostWndProc;

            Native.WNDCLASSEX wc = new Native.WNDCLASSEX();
            wc.cbSize = (uint)Marshal.SizeOf(typeof(Native.WNDCLASSEX));
            wc.lpfnWndProc = _wndProcKeepAlive;
            wc.hInstance = hInst;
            wc.lpszClassName = "LlmImeBenchHost";
            Native.RegisterClassEx(ref wc);

            IntPtr hostHwnd = Native.CreateWindowEx(
                0,
                wc.lpszClassName,
                "LLM-IME E2E Keystroke Probe",
                Native.WS_OVERLAPPEDWINDOW | Native.WS_VISIBLE,
                100, 100, 640, 320,
                IntPtr.Zero, IntPtr.Zero, hInst, IntPtr.Zero);

            _editHwnd = Native.CreateWindowEx(
                0,
                "EDIT",
                "",
                Native.WS_CHILD | Native.WS_VISIBLE | Native.ES_MULTILINE | Native.ES_AUTOVSCROLL,
                16, 16, 592, 240,
                hostHwnd, (IntPtr)Native.EDIT_ID, hInst, IntPtr.Zero);

            Native.SetForegroundWindow(hostHwnd);
            Native.SetFocus(_editHwnd);
            PumpMessages();
            Thread.Sleep(250);

            _eventProcKeepAlive = OnWinEvent;
            IntPtr hook = Native.SetWinEventHook(
                Native.EVENT_OBJECT_IME_SHOW,
                Native.EVENT_OBJECT_IME_CHANGE,
                IntPtr.Zero,
                _eventProcKeepAlive,
                0, 0,
                Native.WINEVENT_OUTOFCONTEXT);

            List<double> tPreedit = new List<double>();
            List<double> tCandidateReady = new List<double>();
            List<double> tPresented = new List<double>();
            List<double> tCommit = new List<double>();
            List<double> tBurstTail = new List<double>();
            int physicalKeys = 0;
            int completedKeys = 0;
            int cancelledKeys = 0;
            int commits = 0;
            int chars = 0;

            try
            {
                // Paced rounds: measure t_preedit, t_candidate_ready, optional t_presented, t_commit.
                for (int r = 0; r < rounds; r++)
                {
                    Native.SetWindowText(_editHwnd, "");
                    PumpMessages();

                    for (int k = 0; k < keys.Length; k++)
                    {
                        Volatile.Write(ref _lastPreeditQpc, 0);
                        Volatile.Write(ref _lastImeShowQpc, 0);
                        Volatile.Write(ref _lastImeChangeQpc, 0);

                        long tSend = QpcNow();
                        SendVk(CharToVk(keys[k]));
                        physicalKeys++;

                        if (WaitFor(() => Volatile.Read(ref _lastPreeditQpc) > tSend, 500))
                        {
                            tPreedit.Add(QpcDiffMs(tSend, Volatile.Read(ref _lastPreeditQpc)));
                        }

                        bool gotIme = WaitFor(
                            () => Volatile.Read(ref _lastImeChangeQpc) > tSend ||
                                  Volatile.Read(ref _lastImeShowQpc) > tSend,
                            1500);
                        if (gotIme)
                        {
                            completedKeys++;
                            long ready = Math.Max(
                                Volatile.Read(ref _lastImeChangeQpc),
                                Volatile.Read(ref _lastImeShowQpc));
                            tCandidateReady.Add(QpcDiffMs(tSend, ready));
                            if (measureDwm)
                            {
                                Native.DwmFlush();
                                tPresented.Add(QpcDiffMs(tSend, QpcNow()));
                            }
                        }
                        if (k + 1 < keys.Length && intervalMs > 0)
                        {
                            Thread.Sleep(intervalMs);
                        }
                    }

                    string beforeCommit = GetEditText();
                    Volatile.Write(ref _lastImeHideQpc, 0);
                    long tCommitSend = QpcNow();
                    SendVk(Native.VK_SPACE);
                    bool committed = WaitFor(
                        () => Volatile.Read(ref _lastImeHideQpc) > tCommitSend ||
                              GetEditText() != beforeCommit,
                        1500);
                    if (committed)
                    {
                        commits++;
                        string afterCommit = GetEditText();
                        int delta = afterCommit.Length - beforeCommit.Length;
                        if (delta > 0) chars += delta;
                        long hide = Volatile.Read(ref _lastImeHideQpc);
                        tCommit.Add(QpcDiffMs(tCommitSend, hide > tCommitSend ? hide : QpcNow()));
                    }
                    Thread.Sleep(100);
                }

                // Burst rounds: fast keystroke sequence measuring tail candidate update latency.
                for (int r = 0; r < rounds; r++)
                {
                    Native.SetWindowText(_editHwnd, "");
                    PumpMessages();
                    long lastSend = 0;

                    for (int k = 0; k < keys.Length; k++)
                    {
                        Volatile.Write(ref _lastImeChangeQpc, 0);
                        lastSend = QpcNow();
                        SendVk(CharToVk(keys[k]));
                        physicalKeys++;
                        if (k + 1 < keys.Length && burstIntervalMs > 0)
                        {
                            Thread.Sleep(burstIntervalMs);
                        }
                    }

                    if (lastSend > 0 && WaitFor(() => Volatile.Read(ref _lastImeChangeQpc) > lastSend, 2000))
                    {
                        completedKeys++;
                        tBurstTail.Add(QpcDiffMs(lastSend, Volatile.Read(ref _lastImeChangeQpc)));
                    }

                    SendVk(Native.VK_ESCAPE);
                    PumpMessages();
                    Thread.Sleep(100);
                }
            }
            finally
            {
                if (hook != IntPtr.Zero) Native.UnhookWinEvent(hook);
                if (hostHwnd != IntPtr.Zero) Native.DestroyWindow(hostHwnd);
            }

            string escapedKeys = keys.Replace("\\", "\\\\").Replace("\"", "\\\"");
            string json = "{" +
                "\"keys\":\"" + escapedKeys + "\"," +
                "\"rounds\":" + rounds + "," +
                "\"intervalMs\":" + intervalMs + "," +
                "\"burstIntervalMs\":" + burstIntervalMs + "," +
                "\"measureDwm\":" + (measureDwm ? "true" : "false") + "," +
                "\"physicalKeys\":" + physicalKeys + "," +
                "\"completedKeys\":" + completedKeys + "," +
                "\"cancelledKeys\":" + cancelledKeys + "," +
                "\"commits\":" + commits + "," +
                "\"chars\":" + chars + "," +
                "\"candP50\":" + Percentile(tCandidateReady, 50).ToString("F2", CultureInfo.InvariantCulture) + "," +
                "\"candP95\":" + Percentile(tCandidateReady, 95).ToString("F2", CultureInfo.InvariantCulture) + "," +
                "\"candP99\":" + Percentile(tCandidateReady, 99).ToString("F2", CultureInfo.InvariantCulture) + "," +
                BuildSummary("t_preedit", tPreedit) + "," +
                BuildSummary("t_candidate_ready", tCandidateReady) + "," +
                BuildSummary("t_presented", tPresented) + "," +
                BuildSummary("t_commit", tCommit) + "," +
                BuildSummary("t_burst_tail", tBurstTail) +
                "}";

            if (!string.IsNullOrEmpty(outPath))
            {
                string dir = Path.GetDirectoryName(outPath);
                if (!string.IsNullOrEmpty(dir)) Directory.CreateDirectory(dir);
                File.WriteAllText(outPath, json + Environment.NewLine, Encoding.ASCII);
            }

            Console.WriteLine(json);
            return 0;
        }
    }
}
