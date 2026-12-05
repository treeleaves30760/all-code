// Starts a process suspended inside a fresh Job object, resumes it, waits, and
// reports wall time plus whole-tree accounting: how many processes the tree
// created (every child counts), total user/kernel CPU, and I/O bytes read.
// Loaded by bench-cli.ps1 with Add-Type; no admin rights needed.
using System;
using System.ComponentModel;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text;

public static class AlcBenchJob
{
    [StructLayout(LayoutKind.Sequential)]
    struct STARTUPINFO
    {
        public int cb; public string lpReserved; public string lpDesktop; public string lpTitle;
        public int dwX, dwY, dwXSize, dwYSize, dwXCountChars, dwYCountChars, dwFillAttribute, dwFlags;
        public short wShowWindow, cbReserved2; public IntPtr lpReserved2, hStdInput, hStdOutput, hStdError;
    }
    [StructLayout(LayoutKind.Sequential)]
    struct PROCESS_INFORMATION { public IntPtr hProcess, hThread; public int dwProcessId, dwThreadId; }
    [StructLayout(LayoutKind.Sequential)]
    struct SECURITY_ATTRIBUTES { public int nLength; public IntPtr lpSecurityDescriptor; public bool bInheritHandle; }
    [StructLayout(LayoutKind.Sequential)]
    struct BASIC_ACCOUNTING
    {
        public long TotalUserTime, TotalKernelTime, ThisPeriodTotalUserTime, ThisPeriodTotalKernelTime;
        public int TotalPageFaultCount, TotalProcesses, ActiveProcesses, TotalTerminatedProcesses;
    }
    [StructLayout(LayoutKind.Sequential)]
    struct IO_COUNTERS
    {
        public ulong ReadOperationCount, WriteOperationCount, OtherOperationCount;
        public ulong ReadTransferCount, WriteTransferCount, OtherTransferCount;
    }
    [StructLayout(LayoutKind.Sequential)]
    struct BASIC_AND_IO { public BASIC_ACCOUNTING Basic; public IO_COUNTERS Io; }
    [StructLayout(LayoutKind.Sequential)]
    struct BASIC_LIMIT
    {
        public long PerProcessUserTimeLimit, PerJobUserTimeLimit;
        public uint LimitFlags;
        public UIntPtr MinimumWorkingSetSize, MaximumWorkingSetSize;
        public uint ActiveProcessLimit;
        public UIntPtr Affinity;
        public uint PriorityClass, SchedulingClass;
    }
    [StructLayout(LayoutKind.Sequential)]
    struct EXTENDED_LIMIT
    {
        public BASIC_LIMIT Basic; public IO_COUNTERS Io;
        public UIntPtr ProcessMemoryLimit, JobMemoryLimit, PeakProcessMemoryUsed, PeakJobMemoryUsed;
    }
    const int JobObjectExtendedLimitInformation = 9;
    const uint JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE = 0x2000;
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool SetInformationJobObject(IntPtr job, int cls, ref EXTENDED_LIMIT info, int len);

    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern bool CreateProcessW(string app, StringBuilder cmd, IntPtr pa, IntPtr ta, bool inherit,
        uint flags, IntPtr env, string cwd, ref STARTUPINFO si, out PROCESS_INFORMATION pi);
    [DllImport("kernel32.dll", SetLastError = true)] static extern IntPtr CreateJobObjectW(IntPtr a, IntPtr name);
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool AssignProcessToJobObject(IntPtr job, IntPtr proc);
    [DllImport("kernel32.dll", SetLastError = true)] static extern uint ResumeThread(IntPtr t);
    [DllImport("kernel32.dll", SetLastError = true)] static extern uint WaitForSingleObject(IntPtr h, uint ms);
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool GetExitCodeProcess(IntPtr h, out uint code);
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool TerminateJobObject(IntPtr job, uint code);
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool CloseHandle(IntPtr h);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool QueryInformationJobObject(IntPtr job, int cls, out BASIC_AND_IO info, int len, IntPtr ret);
    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern IntPtr CreateFileW(string name, uint access, uint share, ref SECURITY_ATTRIBUTES sa, uint disp, uint flags, IntPtr t);

    [DllImport("kernel32.dll")] static extern IntPtr GetConsoleWindow();
    [DllImport("kernel32.dll")] static extern uint GetConsoleProcessList(uint[] list, uint count);
    static uint ConsoleFlags { get { return GetConsoleProcessList(new uint[1], 1) > 0 ? 0u : 0x08000000u; } }

    public class Result
    {
        public double Ms; public int Exit; public bool TimedOut;
        public int Processes; public double UserMs; public double KernelMs;
        public double ReadMB; public ulong ReadOps;
        public long StartUnixUs; // precise wall clock just before CreateProcess (for matching in-process traces)
    }

    // stdin/stdout/stderr all go to NUL (no TTY, nothing can block on input).
    [DllImport("kernel32.dll")] static extern void GetSystemTimePreciseAsFileTime(out long ft);

    public static Result Run(string commandLine, string cwd, int timeoutMs) { return Run(commandLine, cwd, timeoutMs, null); }

    // stderrPath: optional file that receives the tree's stderr (e.g. ALC_TRACE lines).
    public static Result Run(string commandLine, string cwd, int timeoutMs, string stderrPath)
    {
        var sa = new SECURITY_ATTRIBUTES { nLength = Marshal.SizeOf(typeof(SECURITY_ATTRIBUTES)), bInheritHandle = true };
        IntPtr nul = CreateFileW("NUL", 0xC0000000, 3, ref sa, 3, 0, IntPtr.Zero);
        IntPtr err = stderrPath == null ? nul : CreateFileW(stderrPath, 0x40000000, 3, ref sa, 2, 0, IntPtr.Zero);
        var si = new STARTUPINFO { cb = Marshal.SizeOf(typeof(STARTUPINFO)), dwFlags = 0x100,
            hStdInput = nul, hStdOutput = nul, hStdError = err };
        IntPtr job = CreateJobObjectW(IntPtr.Zero, IntPtr.Zero);
        if (job == IntPtr.Zero) throw new Win32Exception(Marshal.GetLastWin32Error(), "CreateJobObject");
        // The job's last handle closing kills whatever is still in it. That
        // handle is this host's: if the host is killed mid-run, Windows closes
        // it and the measured tree goes with it, instead of running on as
        // orphans nobody started on purpose. (A normal run closes it below,
        // after the command has exited; anything the command left behind in
        // its tree is ended then too.)
        var limit = new EXTENDED_LIMIT();
        limit.Basic.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if (!SetInformationJobObject(job, JobObjectExtendedLimitInformation, ref limit, Marshal.SizeOf(typeof(EXTENDED_LIMIT))))
            throw new Win32Exception(Marshal.GetLastWin32Error(), "SetInformationJobObject");
        PROCESS_INFORMATION pi;
        long ft; GetSystemTimePreciseAsFileTime(out ft);
        var sw = Stopwatch.StartNew();
        // CREATE_SUSPENDED, plus CREATE_NO_WINDOW only when this host has no console of its own
        // (inheriting the console avoids an extra conhost.exe per run, as in a real terminal).
        if (!CreateProcessW(null, new StringBuilder(commandLine), IntPtr.Zero, IntPtr.Zero, true,
                0x00000004 | ConsoleFlags, IntPtr.Zero, cwd, ref si, out pi))
            throw new Win32Exception(Marshal.GetLastWin32Error(), commandLine);
        if (!AssignProcessToJobObject(job, pi.hProcess))
            throw new Win32Exception(Marshal.GetLastWin32Error(), "AssignProcessToJobObject");
        ResumeThread(pi.hThread);
        bool timedOut = WaitForSingleObject(pi.hProcess, (uint)timeoutMs) != 0;
        if (timedOut) { TerminateJobObject(job, 1); WaitForSingleObject(pi.hProcess, 10000); }
        sw.Stop();
        uint code; GetExitCodeProcess(pi.hProcess, out code);
        BASIC_AND_IO info;
        QueryInformationJobObject(job, 8, out info, Marshal.SizeOf(typeof(BASIC_AND_IO)), IntPtr.Zero);
        CloseHandle(pi.hThread); CloseHandle(pi.hProcess); CloseHandle(job); CloseHandle(nul); if (err != nul) CloseHandle(err);
        return new Result {
            Ms = sw.Elapsed.TotalMilliseconds, Exit = timedOut ? -1 : (int)code, TimedOut = timedOut,
            Processes = info.Basic.TotalProcesses,
            UserMs = info.Basic.TotalUserTime / 10000.0, KernelMs = info.Basic.TotalKernelTime / 10000.0,
            ReadMB = info.Io.ReadTransferCount / 1048576.0, ReadOps = info.Io.ReadOperationCount,
            StartUnixUs = (ft - 116444736000000000L) / 10
        };
    }
}
