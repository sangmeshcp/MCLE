using System.Collections;
using System.Diagnostics;
using System.Text.Json;

namespace Mcle.Testing;

/// <summary>How to start an instance. Unset values come from the environment.</summary>
public sealed record McleOptions
{
    /// <summary>The mcle binary, overriding <c>MCLE_BIN</c> and <c>PATH</c>.</summary>
    public string? Binary { get; init; }

    /// <summary>A running server to share, overriding <c>MCLE_ENDPOINT</c>.</summary>
    public string? Endpoint { get; init; }

    /// <summary>Extra <c>mcle start</c> flags, such as <c>--iam</c>, <c>enforce</c>.</summary>
    public IReadOnlyList<string> Args { get; init; } = Array.Empty<string>();

    /// <summary>The environment to read settings from and to give the process.</summary>
    public IReadOnlyDictionary<string, string>? Environment { get; init; }

    /// <summary>Where warnings go; standard error by default.</summary>
    public Action<string>? OnWarning { get; init; }
}

/// <summary>One MCLE server: a process this one runs, or a shared one.</summary>
/// <remarks>
/// The process is stopped on dispose, and also when this process ends in any way, including
/// being killed. Linux and macOS only.
/// </remarks>
public sealed class McleInstance : IAsyncDisposable, IDisposable
{
    // Runs mcle under a shell that watches its standard input, a pipe from this process. The
    // pipe closes on dispose and when this process dies, however it dies; the shell then stops
    // mcle and removes the temporary directory.
    private static readonly string Watchdog = string.Join('\n',
        "exec >/dev/null 2>&1",
        "log=$1 dir=$2",
        "shift 2",
        "\"$@\" >\"$log\" 2>&1 </dev/null &",
        "pid=$!",
        "trap 'kill \"$pid\"' INT TERM HUP",
        "exec 3<&0",
        "{",
        "  cat <&3",
        // mcle has already gone when it failed to start: leave its log for the caller to read.
        "  kill \"$pid\" || sleep 5",
        "  n=0",
        "  while kill -0 \"$pid\"; do",
        "    n=$((n + 1))",
        "    [ \"$n\" -lt 100 ] || kill -9 \"$pid\"",
        "    sleep 0.1",
        "  done",
        "  rm -rf -- \"$dir\"",
        "} &",
        "exec 3<&-",
        "wait \"$pid\"",
        "status=$?",
        "while kill -0 \"$pid\"; do",
        "  wait \"$pid\"",
        "  status=$?",
        "done",
        "exit \"$status\"");

    private readonly Process? _process;
    private readonly string? _directory;
    private bool _disposed;

    private McleInstance(McleClient client, Process? process, string? directory)
    {
        Client = client;
        _process = process;
        _directory = directory;
    }

    /// <summary>A client of the whole instance, or of a shared one's default sandbox.</summary>
    public McleClient Client { get; }

    /// <summary>A new isolated sandbox; dispose it when done.</summary>
    public Task<McleSandbox> CreateSandboxAsync() => Client.CreateSandboxAsync();

    /// <summary>
    /// Attaches to <c>MCLE_ENDPOINT</c> if set, and otherwise runs <c>mcle start</c> on free
    /// ports.
    /// </summary>
    public static async Task<McleInstance> StartAsync(McleOptions? options = null)
    {
        options ??= new McleOptions();
        var env = options.Environment ?? System.Environment.GetEnvironmentVariables()
            .Cast<DictionaryEntry>()
            .ToDictionary(e => (string)e.Key, e => (string)(e.Value ?? ""));
        var warn = options.OnWarning ?? McleClient.WarnToStandardError;
        var endpoint = options.Endpoint ?? Setting(env, "MCLE_ENDPOINT");
        if (endpoint is null)
        {
            return await RunAsync(options, env, warn).ConfigureAwait(false);
        }
        var shared = new McleClient(endpoint, false, null, new Dictionary<string, string>(), warn);
        await shared.ReadyAsync().ConfigureAwait(false);
        return new McleInstance(shared, null, null);
    }

    private static string? Setting(IReadOnlyDictionary<string, string> env, string name) =>
        env.TryGetValue(name, out var value) && value.Length > 0 ? value : null;

    private static string FindBinary(McleOptions options, IReadOnlyDictionary<string, string> env)
    {
        var binary = options.Binary ?? Setting(env, "MCLE_BIN")
            ?? (Setting(env, "PATH") ?? "").Split(Path.PathSeparator)
                .Select(d => Path.GetFullPath(Path.Combine(d.Length == 0 ? "." : d, "mcle")))
                .FirstOrDefault(IsExecutable)
            ?? throw new McleException(
                "no mcle binary: set MCLE_BIN, put mcle on PATH, or set MCLE_ENDPOINT");
        // A bare name is looked up on PATH by the shell.
        if (binary.Contains('/') && !IsExecutable(binary))
        {
            throw new McleException($"cannot run mcle: {binary} is not an executable file");
        }
        return binary;
    }

    private static bool IsExecutable(string path) => !OperatingSystem.IsWindows()
        && File.Exists(path)
        && (File.GetUnixFileMode(path) & (UnixFileMode.UserExecute | UnixFileMode.GroupExecute
            | UnixFileMode.OtherExecute)) != 0;

    private static async Task<McleInstance> RunAsync(McleOptions options,
        IReadOnlyDictionary<string, string> env, Action<string> warn)
    {
        if (OperatingSystem.IsWindows())
        {
            throw new McleException("mcle runs on Linux and macOS; set MCLE_ENDPOINT");
        }
        var binary = FindBinary(options, env);
        var directory = Directory.CreateTempSubdirectory("mcle-test-").FullName;
        var portFile = Path.Combine(directory, "ports.json");
        var log = Path.Combine(directory, "mcle.log");
        // A private CA, so parallel instances do not race to create the shared one.
        var caDir = Setting(env, "MCLE_CA_DIR") ?? Path.Combine(directory, "ca");

        var start = new ProcessStartInfo("/bin/sh")
        {
            RedirectStandardInput = true,
            UseShellExecute = false,
        };
        var command = new List<string>
        {
            "-c", Watchdog, "mcle-watchdog", log, directory, binary, "start", "--port", "0",
            "--port-file", portFile, "--ca-dir", caDir,
        };
        foreach (var wire in new[] { "kafka", "amqp", "registry", "dns" })
        {
            command.AddRange(new[] { $"--{wire}-port", "0" });
        }
        foreach (var argument in command.Concat(options.Args))
        {
            start.ArgumentList.Add(argument);
        }
        start.Environment.Clear();
        foreach (var (name, value) in env)
        {
            start.Environment[name] = value;
        }

        Process? process = null;
        try
        {
            process = Process.Start(start) ?? throw new McleException("cannot run mcle");
            var client = await AwaitReadyAsync(process, portFile, log,
                Path.Combine(caDir, "ca.pem"), warn).ConfigureAwait(false);
            return new McleInstance(client, process, directory);
        }
        catch
        {
            Stop(process, directory);
            throw;
        }
    }

    private static async Task<McleClient> AwaitReadyAsync(Process process, string portFile,
        string log, string caPath, Action<string> warn)
    {
        var clock = Stopwatch.StartNew();
        while (true)
        {
            try
            {
                using var ports = JsonDocument.Parse(await File.ReadAllTextAsync(portFile)
                    .ConfigureAwait(false));
                var wire = new Dictionary<string, string>();
                foreach (var (key, name, scheme) in new[]
                {
                    ("kafka", "MCLE_KAFKA_BOOTSTRAP", ""), ("amqp", "MCLE_AMQP_ENDPOINT", "amqp://"),
                    ("registry", "MCLE_REGISTRY", ""), ("dns", "MCLE_DNS", ""),
                })
                {
                    if (ports.RootElement.TryGetProperty(key, out var port)
                        && port.ValueKind == JsonValueKind.Number)
                    {
                        wire[name] = $"{scheme}127.0.0.1:{port.GetInt32()}";
                    }
                }
                var http = ports.RootElement.GetProperty("http").GetInt32();
                var client = new McleClient($"http://127.0.0.1:{http}", true, caPath, wire, warn);
                await client.ReadyAsync().ConfigureAwait(false);
                return client;
            }
            catch (Exception e) when (e is IOException or JsonException or KeyNotFoundException
                or McleException)
            {
                // Not listening yet.
            }
            var why = process.HasExited ? $"mcle exited with {process.ExitCode}"
                : clock.Elapsed > TimeSpan.FromSeconds(30) ? "mcle was not ready after 30s"
                : null;
            if (why is not null)
            {
                var tail = File.Exists(log)
                    ? await File.ReadAllTextAsync(log).ConfigureAwait(false) : "";
                throw new McleException($"{why}\n{tail[Math.Max(0, tail.Length - 2000)..]}");
            }
            await Task.Delay(20).ConfigureAwait(false);
        }
    }

    private static void Stop(Process? process, string? directory)
    {
        if (process is not null)
        {
            process.StandardInput.Close();
            if (!process.WaitForExit(TimeSpan.FromSeconds(15)))
            {
                process.Kill();
            }
            process.Dispose();
        }
        if (directory is not null)
        {
            try
            {
                Directory.Delete(directory, recursive: true);
            }
            catch (IOException)
            {
                // The watchdog removes the same directory; either may get there first.
            }
        }
    }

    /// <summary>Stops a server this instance started. A shared one keeps running.</summary>
    public async ValueTask DisposeAsync()
    {
        if (_disposed)
        {
            return;
        }
        _disposed = true;
        try
        {
            await Client.DisposeAsync().ConfigureAwait(false);
        }
        finally
        {
            Stop(_process, _directory);
        }
    }

    public void Dispose() => DisposeAsync().AsTask().GetAwaiter().GetResult();
}
