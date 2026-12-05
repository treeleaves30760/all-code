// A stand-in for every external program alc can start (the agent CLIs and
// pairmux), so a benchmark never runs a real one. Compiled once by
// BenchSafety.ps1 (Add-Type -OutputType ConsoleApplication) and copied under
// each program's name; what it answers depends on the name it was started as.
//
//   <agent> --version | -v | version   prints "<agent> 0.0.0-alc-bench-stub", exit 0
//                                     (codex: "codex-cli 0.0.0-alc-bench-stub", the
//                                      shape `alc doctor` parses)
//   codex login status                 prints "Not logged in (alc bench stub)", exit 1
//   pairmux version | --version        prints "1.10.0" (the oldest pairmux --mux accepts), exit 0
//   claude, with ALC_BENCH_STUB_MODE=model and no arguments a real agent would
//                                     not be launched with: an interactive session that,
//                                     for every line typed, prints
//                                     "Set model to Bench <n> for this session only" and,
//                                     on the next line, "S<unix microseconds>E", the
//                                     precise wall clock taken just before that line was
//                                     written (model-latency.mjs reads it).
//   claude, with ALC_BENCH_STUB_MODE=flood or tui (terminal-load.mjs): an interactive
//                                     session that loads the terminal on demand. Keys:
//                                     'g' starts the load, 'q' stops it, 'm' prints a
//                                     moderate burst ("<MARK-EARLY>", 3000 numbered
//                                     "burst ####" lines, "<MARK-END>"), any other key
//                                     is echoed at once as "<E####>" (#### counts echoes),
//                                     so input-to-echo latency can be read under load.
//                                     flood: coloured 160-column lines, unthrottled.
//                                     tui: a full-screen repaint of the console's size
//                                     (every row, a colour change every 8 columns) about
//                                     30 times a second, the last row kept for echoes.
//   anything else                      a line on stderr saying it refused, exit 2
//
// Every call is appended to stub-calls.log beside the stub: "<program> <args>",
// one line per call, so a benchmark can count calls.
// Answers come back in a few milliseconds, which a real agent CLI does not do:
// a benchmark that uses these measures alc's own cost, not the tools'.
using System;
using System.IO;
using System.Runtime.InteropServices;
using System.Threading;

public static class AlcBenchStubAgent
{
    [DllImport("kernel32.dll")] static extern void GetSystemTimePreciseAsFileTime(out long ft);

    static long UnixMicros()
    {
        long ft; GetSystemTimePreciseAsFileTime(out ft);
        return (ft - 116444736000000000L) / 10;
    }

    static void Log(string self, string program, string[] args)
    {
        // Beside the stub rather than named by a variable: alc runs pairmux
        // with a cleared environment, which would lose it.
        string path = Path.Combine(Path.GetDirectoryName(self), "stub-calls.log");
        string line = program + " " + string.Join(" ", args) + Environment.NewLine;
        // Probes run side by side (doctor asks codex twice at once): retry a
        // sharing violation instead of losing the line.
        for (int attempt = 0; attempt < 50; attempt++)
        {
            try { File.AppendAllText(path, line); return; }
            catch (IOException) { Thread.Sleep(2); }
        }
    }

    public static int Main(string[] args)
    {
        string self = System.Diagnostics.Process.GetCurrentProcess().MainModule.FileName;
        string program = Path.GetFileNameWithoutExtension(self).ToLowerInvariant();
        Log(self, program, args);
        string all = string.Join(" ", args);
        bool asksVersion = args.Length == 1 && (args[0] == "--version" || args[0] == "-v" || args[0] == "version" || args[0] == "-V");

        if (program == "pairmux")
        {
            if (asksVersion) { Console.Out.Write("1.10.0\n"); return 0; }
            Console.Error.WriteLine("alc bench stub (pairmux): not a real pairmux; refusing: " + all);
            return 2;
        }
        if (asksVersion)
        {
            Console.Out.Write((program == "codex" ? "codex-cli" : program) + " 0.0.0-alc-bench-stub\n");
            return 0;
        }
        if (program == "codex" && all == "login status")
        {
            Console.Out.Write("Not logged in (alc bench stub)\n");
            return 1;
        }
        string mode = Environment.GetEnvironmentVariable("ALC_BENCH_STUB_MODE");
        if (mode == "model")
        {
            return ModelSession();
        }
        if (mode == "flood" || mode == "tui")
        {
            return LoadSession(mode == "tui");
        }
        Console.Error.WriteLine("alc bench stub (" + program + "): not a real agent; refusing: " + all);
        return 2;
    }

    // An interactive "agent" that changes model on every line it is sent.
    static int ModelSession()
    {
        Console.Out.Write("alc bench stub ready\r\n");
        Console.Out.Flush();
        int n = 0;
        while (true)
        {
            string line = Console.ReadLine();
            if (line == null) { Thread.Sleep(Timeout.Infinite); }
            n++;
            long at = UnixMicros();
            Console.Out.Write("Set model to Bench " + n + " for this session only\r\n");
            Console.Out.Flush();
            Console.Out.Write("S" + at + "E\r\n");
            Console.Out.Flush();
        }
    }

    static readonly object Gate = new object();
    static Stream Out;
    static volatile bool Loading;
    static int Echoes;

    static void Emit(string text)
    {
        byte[] bytes = System.Text.Encoding.UTF8.GetBytes(text);
        lock (Gate) { Out.Write(bytes, 0, bytes.Length); Out.Flush(); }
    }

    static void Size(out int cols, out int rows)
    {
        cols = 80; rows = 24;
        try { cols = Math.Max(20, Console.WindowWidth); rows = Math.Max(4, Console.WindowHeight); } catch { }
    }

    // A terminal load that runs while 'g' has been pressed, with an echo for
    // every other key that is written the moment the key is read.
    static int LoadSession(bool tui)
    {
        Out = Console.OpenStandardOutput();
        Emit("alc bench stub ready\r\n");
        Thread load = new Thread(() => { if (tui) Repaint(); else Flood(); });
        load.IsBackground = true;
        load.Start();
        while (true)
        {
            ConsoleKeyInfo key;
            try { key = Console.ReadKey(true); } catch { Thread.Sleep(Timeout.Infinite); return 0; }
            if (key.KeyChar == 'g') { Loading = true; continue; }
            if (key.KeyChar == 'q') { Loading = false; continue; }
            if (key.KeyChar == 'm') { Burst(); continue; }
            int n = Interlocked.Increment(ref Echoes);
            string mark = "<E" + n.ToString("D4") + ">";
            if (tui)
            {
                int cols, rows; Size(out cols, out rows);
                Emit("\x1b[" + rows + ";1H\x1b[0m" + mark);
            }
            else
            {
                Emit("\x1b[0m" + mark + "\r\n");
            }
        }
    }

    // A moderate burst, the size of a long tool result: a marker line, then
    // BurstLines numbered lines of 91 characters (about 280 KB), all at once.
    // terminal-load.mjs checks every one of them reaches the scrollback.
    public const int BurstLines = 3000;

    static void Burst()
    {
        string filler = "the quick brown fox jumps over the lazy dog 0123456789 ";
        while (filler.Length < 200) filler += filler;
        var text = new System.Text.StringBuilder();
        text.Append("\x1b[0m<MARK-EARLY>\r\n");
        for (int i = 0; i < BurstLines; i++)
        {
            text.Append("burst ").Append(i.ToString("D4")).Append(' ').Append(filler, i % 40, 80).Append("\r\n");
        }
        text.Append("<MARK-END>\r\n");
        Emit(text.ToString());
    }

    static void Flood()
    {
        string filler = "the quick brown fox jumps over the lazy dog 0123456789 ";
        while (filler.Length < 200) filler += filler;
        long k = 0;
        var batch = new System.Text.StringBuilder();
        while (true)
        {
            if (!Loading) { Thread.Sleep(5); continue; }
            batch.Clear();
            for (int i = 0; i < 32; i++, k++)
            {
                batch.Append("\x1b[3").Append((char)('1' + (k % 7))).Append('m').Append(k.ToString("D8")).Append(' ');
                batch.Append(filler, (int)(k % 40), 150).Append("\x1b[0m\r\n");
            }
            Emit(batch.ToString());
        }
    }

    static void Repaint()
    {
        const string letters = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
        var frame = new System.Text.StringBuilder();
        var clock = System.Diagnostics.Stopwatch.StartNew();
        long f = 0;
        while (true)
        {
            if (!Loading) { Thread.Sleep(5); continue; }
            long due = (long)(f * 1000.0 / 30);
            long wait = due - clock.ElapsedMilliseconds;
            if (wait > 0) Thread.Sleep((int)wait);
            int cols, rows; Size(out cols, out rows);
            frame.Clear();
            frame.Append("\x1b[?25l");
            for (int r = 1; r < rows; r++)
            {
                frame.Append("\x1b[").Append(r).Append(";1H\x1b[48;5;").Append(232 + (int)((r + f) % 24)).Append('m');
                for (int c = 0; c < cols; c++)
                {
                    if (c % 8 == 0) frame.Append("\x1b[38;5;").Append(16 + (int)((r * 7 + c / 8 + f) % 216)).Append('m');
                    frame.Append(letters[(int)((r + c + f) % letters.Length)]);
                }
            }
            frame.Append("\x1b[0m");
            Emit(frame.ToString());
            f++;
        }
    }
}
