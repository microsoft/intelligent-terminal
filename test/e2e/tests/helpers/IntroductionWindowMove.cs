// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Threading;

namespace ItE2E
{
    public sealed class IntroductionWindowMove : IDisposable
    {
        [StructLayout(LayoutKind.Sequential)]
        private struct Rect { public int Left, Top, Right, Bottom; }

        [DllImport("user32.dll", SetLastError = true)]
        private static extern bool GetWindowRect(IntPtr window, out Rect bounds);

        [DllImport("user32.dll", SetLastError = true)]
        private static extern bool SetWindowPos(IntPtr window, IntPtr after, int x, int y, int width, int height, uint flags);

        [DllImport("user32.dll", SetLastError = true)]
        private static extern uint GetWindowThreadProcessId(IntPtr window, out uint pid);

        [DllImport("user32.dll")]
        public static extern uint GetDpiForWindow(IntPtr window);

        private readonly ManualResetEventSlim stop = new ManualResetEventSlim();
        private readonly Thread worker;
        private readonly IntPtr window;
        public Exception Error { get; private set; }
        public int Moves { get; private set; }

        public IntroductionWindowMove(int pid, long hwnd)
        {
            window = new IntPtr(hwnd);
            uint owner;
            Rect bounds;
            if (GetWindowThreadProcessId(window, out owner) == 0 || !GetWindowRect(window, out bounds))
            {
                throw new Win32Exception(Marshal.GetLastWin32Error());
            }
            if (owner != pid) { throw new InvalidOperationException("The move target is not the owned test window."); }
            worker = new Thread(() =>
            {
                try
                {
                    // Interrupt any opening popup before two rendering frames can confirm it.
                    while (!stop.IsSet)
                    {
                        if (!SetWindowPos(window, IntPtr.Zero, bounds.Left + Moves % 2, bounds.Top, 0, 0, 0x0415))
                        {
                            throw new Win32Exception(Marshal.GetLastWin32Error());
                        }
                        ++Moves;
                        if (stop.Wait(1)) { break; }
                    }
                }
                catch (Exception error) { Error = error; }
            });
            worker.IsBackground = true;
            worker.Start();
        }

        public void Resize(int width, int height)
        {
            // Bypass desktop tracking bounds only for this owned test window.
            if (!SetWindowPos(window, IntPtr.Zero, 0, 0, width, height, 0x0416))
            {
                throw new Win32Exception(Marshal.GetLastWin32Error());
            }
        }

        public void Dispose()
        {
            stop.Set();
            if (!worker.Join(TimeSpan.FromSeconds(10)))
            {
                throw new TimeoutException("The owned introduction window move did not finish.");
            }
            stop.Dispose();
        }
    }
}
