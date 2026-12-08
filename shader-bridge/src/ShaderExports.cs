// shader-bridge/src/ShaderExports.cs -- the C surface of the NativeAOT shader bridge.
//
// Three rules come straight from the architecture decision (and from what a managed exception
// does on iOS: it terminates the process, it does not unwind into C):
//   1. every export is [UnmanagedCallersOnly] with blittable arguments only;
//   2. every body is wrapped in try/catch -- nothing managed may cross the ABI;
//   3. strings handed back are malloc'ed here and released by the caller with
//      hyper_shader_bridge_free (the same contract as ibuilder_tool_fn in ibuilder.h).
//
// The translator itself is the engine's own dm/gfx/tools/dmsh_xlate/Program.cs (class SwshXlate),
// compiled in unchanged.  Its Main is private, so it is reached by reflection -- the method is
// rooted with DynamicDependency so NativeAOT keeps it.
using System;
using System.Diagnostics.CodeAnalysis;
using System.IO;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Text;

namespace HyperCore.ShaderBridge;

public static unsafe class ShaderExports
{
    const int OK = 0;
    const int E_ARG = -1;
    const int E_EXCEPTION = -2;

    static MethodInfo _main;

    [ThreadStatic] static StringWriter t_out;
    [ThreadStatic] static StringWriter t_err;

    // Console is process-wide and dmsh_build hands several jobs to several calls at once:
    // each calling thread writes into its own capture, everything else keeps the old writer.
    sealed class Router : TextWriter
    {
        readonly TextWriter _fallback;
        readonly bool _err;
        public Router(TextWriter fallback, bool err) { _fallback = fallback; _err = err; }
        TextWriter Target => (_err ? t_err : t_out) ?? _fallback;
        public override Encoding Encoding => _fallback.Encoding;
        public override void Write(char value) => Target.Write(value);
        public override void Write(string value) => Target.Write(value);
        public override void Write(char[] buffer, int index, int count) => Target.Write(buffer, index, count);
        public override void WriteLine(string value) => Target.WriteLine(value);
        public override void WriteLine() => Target.WriteLine();
        public override void Flush() => Target.Flush();
    }

    static readonly object InstallGate = new object();
    static bool _installed;
    static readonly byte* s_version =
        (byte*)Dup("iBuilderNX-shader-bridge 0.1.0 (dmsh_xlate, Ryujinx.Graphics.Shader, NativeAOT)");

    [DynamicDependency("Main(System.String[])", typeof(SwshXlate))]
    static void Install()
    {
        lock (InstallGate)
        {
            if (_installed) return;
            Console.SetOut(new Router(Console.Out, false));
            Console.SetError(new Router(Console.Error, true));
            _main = typeof(SwshXlate).GetMethod(
                "Main",
                BindingFlags.NonPublic | BindingFlags.Public | BindingFlags.Static,
                null,
                new[] { typeof(string[]) },
                null);
            _installed = true;
        }
    }

    static MethodInfo Main() => _main;

    static string[] Args(int argc, byte** argv)
    {
        var args = new string[argc];
        for (int i = 0; i < argc; i++)
        {
            byte* p = argv[i];
            args[i] = Marshal.PtrToStringUTF8((IntPtr)p) ?? string.Empty;
        }
        return args;
    }

    static char* Dup(string text)
    {
        if (text == null) return null;
        int n = Encoding.UTF8.GetByteCount(text);
        byte* p = (byte*)NativeMemory.Alloc((nuint)n + 1);
        fixed (char* src = text)
            Encoding.UTF8.GetBytes(src, text.Length, p, n);
        p[n] = 0;
        return (char*)p;
    }

    /// hc_ryujinx_translate(argc, argv, &out_stdout, &out_stderr) -> 0 ok, -1 bad argument,
    /// -2 the translator threw (its message is on stderr), else the translator's own exit code.
    /// argv is the command line of dmsh_xlate: program name first, then <jobs.json> <out dir>.
    [UnmanagedCallersOnly(EntryPoint = "hc_ryujinx_translate")]
    public static int Translate(int argc, byte** argv, byte** out_stdout, byte** out_stderr)
    {
        if (out_stdout != null) *out_stdout = null;
        if (out_stderr != null) *out_stderr = null;
        if (argc <= 0 || argv == null) return E_ARG;

        try
        {
            Install();
            // ibuilder_tool_fn carries the program name first; SwshXlate.Main takes exactly
            // <jobs.json> <out dir>, so the program name is dropped, not passed on (measured: with
            // it, the translator tried to open a file called "/dmsh_xlate").
            var args = Args(argc, argv);
            if (args.Length > 0) args = args[1..];

            var outWriter = new StringWriter();
            var errWriter = new StringWriter();
            t_out = outWriter;
            t_err = errWriter;
            int rc;
            try
            {
                var main = Main();
                if (main == null) throw new MissingMethodException("SwshXlate.Main is not in this build");
                object result = main.Invoke(null, new object[] { args });
                rc = result is int i ? i : 0;
            }
            finally
            {
                t_out = null;
                t_err = null;
            }

            if (out_stdout != null) *out_stdout = (byte*)Dup(outWriter.ToString());
            if (out_stderr != null) *out_stderr = (byte*)Dup(errWriter.ToString());
            return rc;
        }
        catch (Exception e)
        {
            // A managed exception must never leave this frame: on iOS it would kill the app.
            Exception inner = e is TargetInvocationException tie && tie.InnerException != null ? tie.InnerException : e;
            if (out_stderr != null)
                *out_stderr = (byte*)Dup(inner.GetType().Name + ": " + inner.Message);
            return E_EXCEPTION;
        }
    }

    /// Releases a string this bridge returned.  NULL is a no-op.
    [UnmanagedCallersOnly(EntryPoint = "hyper_shader_bridge_free")]
    public static void Free(byte* text)
    {
        if (text != null) NativeMemory.Free(text);
    }

    /// Triggers an aggressive blocking gen-2 + LOH compacting GC after Stage 3 shader translation.
    [UnmanagedCallersOnly(EntryPoint = "hc_ryujinx_gc_collect")]
    public static void GcCollect()
    {
        try
        {
            System.Runtime.GCSettings.LargeObjectHeapCompactionMode =
                System.Runtime.GCLargeObjectHeapCompactionMode.CompactOnce;
            GC.Collect(2, GCCollectionMode.Aggressive, true, true);
        }
        catch
        {
        }
    }

    /// "0.1.0+<chain>" -- what the Swift side logs before it trusts the dlopen.
    /// Returns a static NUL-terminated UTF-8 string (never freed by the caller, matching hyper_abi.h).
    [UnmanagedCallersOnly(EntryPoint = "hyper_shader_bridge_version")]
    public static byte* Version() => s_version;
}
