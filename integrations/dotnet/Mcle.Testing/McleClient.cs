using System.Text;
using System.Text.Json;
using System.Text.Json.Serialization;

namespace Mcle.Testing;

/// <summary>
/// Client for the management API (<c>/_mcle</c>) of one instance.
/// </summary>
/// <remarks>
/// An <em>owned</em> instance is one this test run started, so every call it records comes from
/// this run. On a shared instance only the default sandbox (or, for a <see cref="McleSandbox"/>,
/// that sandbox) is read and judged. Fault rules and the clock belong to the whole instance.
/// </remarks>
public class McleClient : IAsyncDisposable, IDisposable
{
    internal const string DefaultSandbox = "default";
    internal const string SandboxHeader = "x-mcle-sandbox";

    // Management calls never go through a proxy.
    private static readonly HttpClient Http = new(new SocketsHttpHandler { UseProxy = false })
    {
        Timeout = TimeSpan.FromSeconds(30),
    };

    private static readonly JsonSerializerOptions Json = new()
    {
        PropertyNamingPolicy = JsonNamingPolicy.SnakeCaseLower,
        DefaultIgnoreCondition = JsonIgnoreCondition.WhenWritingNull,
        // Payloads come from the code under test and may nest deeper than the default allows.
        MaxDepth = 1000,
    };

    internal readonly IReadOnlyDictionary<string, string> Wire;
    internal readonly Action<string> Warn;

    /// <summary>Sandboxes read and judged; null is the whole instance.</summary>
    internal List<string?> Scopes;

    internal HashSet<string> Baseline = new();
    private readonly Dictionary<string, Entry> _seen = new();
    private JsonElement? _faultsBefore;

    internal McleClient(string url, bool owned, string? caPath,
        IReadOnlyDictionary<string, string> wire, Action<string> warn)
    {
        Url = url.TrimEnd('/');
        Owned = owned;
        CaPath = caPath;
        Wire = wire;
        Warn = warn;
        Scopes = new List<string?> { owned ? null : DefaultSandbox };
    }

    /// <summary>
    /// Uses a server that is already running. <paramref name="owned"/> says that only this test
    /// run sends it requests, which lets the assertions judge every call rather than one sandbox.
    /// </summary>
    public static async Task<McleClient> ConnectAsync(string url, bool owned)
    {
        var client = new McleClient(url, owned, null, new Dictionary<string, string>(),
            WarnToStandardError);
        await client.ReadyAsync().ConfigureAwait(false);
        return client;
    }

    internal static void WarnToStandardError(string message) =>
        Console.Error.WriteLine("mcle: warning: " + message);

    public string Url { get; }

    public bool Owned { get; }

    /// <summary>The CA certificate of an instance this run started, for HTTPS clients.</summary>
    public string? CaPath { get; }

    /// <summary>The AWS access key that routes to this client's sandbox.</summary>
    public virtual string AccessKey => "test";

    /// <summary>MCLE accepts any secret.</summary>
    public string SecretAccessKey => "test";

    public string Region => "us-east-1";

    /// <summary>Headers that route a request of any cloud to this client's sandbox.</summary>
    public virtual IReadOnlyDictionary<string, string> Headers => new Dictionary<string, string>();

    /// <summary>
    /// The variables of <c>mcle env</c>, with the addresses of the Kafka, AMQP, registry and DNS
    /// listeners of an instance this run started.
    /// </summary>
    public virtual async Task<IReadOnlyDictionary<string, string>> EnvAsync() =>
        WithWire(await CallAsync<Dictionary<string, string>>(HttpMethod.Get, "env")
            .ConfigureAwait(false));

    internal IReadOnlyDictionary<string, string> WithWire(IReadOnlyDictionary<string, string> env)
    {
        var all = new SortedDictionary<string, string>(StringComparer.Ordinal);
        foreach (var (key, value) in env.Concat(Wire))
        {
            all[key] = value;
        }
        return all;
    }

    /// <summary>
    /// Sets the client variables in this process and clears settings that would override them,
    /// until the returned object is disposed. The environment is shared by every test in the
    /// process, so do not use this while tests run in parallel.
    /// </summary>
    public async Task<IDisposable> ApplyEnvAsync()
    {
        var env = await EnvAsync().ConfigureAwait(false);
        var variables = new EnvironmentScope();
        foreach (string name in Environment.GetEnvironmentVariables().Keys)
        {
            if (name.StartsWith("AWS_ENDPOINT_URL_", StringComparison.Ordinal)
                || name is "AWS_PROFILE" or "AWS_DEFAULT_PROFILE" or "AWS_SESSION_TOKEN"
                    or "AWS_SECURITY_TOKEN" or "AWS_IGNORE_CONFIGURED_ENDPOINT_URLS")
            {
                variables.Set(name, null);
            }
        }
        foreach (var (name, value) in env)
        {
            variables.Set(name, value);
        }
        var host = new Uri(Url).Host;
        foreach (var name in new[] { "NO_PROXY", "no_proxy" })
        {
            var hosts = (Environment.GetEnvironmentVariable(name) ?? "")
                .Split(',', StringSplitOptions.RemoveEmptyEntries)
                .Concat(new[] { "localhost", "127.0.0.1", host })
                .Distinct();
            variables.Set(name, string.Join(',', hosts));
        }
        return variables;
    }

    private sealed class EnvironmentScope : IDisposable
    {
        private readonly Dictionary<string, string?> _before = new();

        public void Set(string name, string? value)
        {
            _before.TryAdd(name, Environment.GetEnvironmentVariable(name));
            Environment.SetEnvironmentVariable(name, value);
        }

        public void Dispose()
        {
            foreach (var (name, value) in _before)
            {
                Environment.SetEnvironmentVariable(name, value);
            }
            _before.Clear();
        }
    }

    internal async Task<string> SendAsync(HttpMethod method, string path, object? body = null,
        string? sandbox = null)
    {
        var what = $"{method} /_mcle/{path}";
        try
        {
            using var request = new HttpRequestMessage(method, $"{Url}/_mcle/{path}");
            if (body is not null)
            {
                request.Content = new StringContent(
                    JsonSerializer.Serialize(body, Json), Encoding.UTF8, "application/json");
            }
            if (sandbox is not null)
            {
                request.Headers.Add(SandboxHeader, sandbox);
            }
            using var response = await Http.SendAsync(request).ConfigureAwait(false);
            var text = await response.Content.ReadAsStringAsync().ConfigureAwait(false);
            if ((int)response.StatusCode >= 300)
            {
                throw new McleException(
                    $"{what}: HTTP {(int)response.StatusCode}: {text.Trim()}");
            }
            return text;
        }
        catch (Exception e) when (e is HttpRequestException or TaskCanceledException
            or UriFormatException)
        {
            throw new McleException($"{what}: {e.Message}", e);
        }
    }

    internal async Task<T> CallAsync<T>(HttpMethod method, string path, object? body = null,
        string? sandbox = null)
    {
        var text = await SendAsync(method, path, body, sandbox).ConfigureAwait(false);
        try
        {
            return JsonSerializer.Deserialize<T>(text, Json)
                ?? throw new McleException($"{method} /_mcle/{path}: empty response");
        }
        catch (JsonException e)
        {
            throw new McleException($"{method} /_mcle/{path}: {e.Message}", e);
        }
    }

    internal Task ReadyAsync() => SendAsync(HttpMethod.Get, "ready");

    private async Task<List<T>> RowsAsync<T>(string path, string query = "")
    {
        var all = new List<T>();
        foreach (var scope in Scopes)
        {
            all.AddRange(await CallAsync<List<T>>(HttpMethod.Get, path + query, sandbox: scope)
                .ConfigureAwait(false));
        }
        return all;
    }

    /// <summary>Queue and stream contents, read without consuming them.</summary>
    public async Task<IReadOnlyList<Message>> MessagesAsync(Filter? filter = null) =>
        await RowsAsync<Message>("messages", filter?.Query() ?? "").ConfigureAwait(false);

    /// <summary>Function calls with payload, result, error and logs.</summary>
    public async Task<IReadOnlyList<Invocation>> InvocationsAsync(Filter? filter = null) =>
        await RowsAsync<Invocation>("invocations", filter?.Query() ?? "").ConfigureAwait(false);

    /// <summary>Email and SMS the emulator captured and did not send, oldest first.</summary>
    public async Task<IReadOnlyList<JsonElement>> MailboxAsync() =>
        await RowsAsync<JsonElement>("mailbox").ConfigureAwait(false);

    /// <summary>Recent API calls, oldest first.</summary>
    public async Task<IReadOnlyList<Request>> RequestsAsync(Filter? filter = null)
    {
        var all = await RowsAsync<Request>("requests", filter?.Query() ?? "").ConfigureAwait(false);
        return all.OrderBy(r => r.Time, StringComparer.Ordinal).ToList();
    }

    /// <summary>Deletes resources and recorded calls. Calls made so far are still judged.</summary>
    public async Task ResetAsync()
    {
        await CollectAsync().ConfigureAwait(false);
        foreach (var scope in Scopes)
        {
            await SendAsync(HttpMethod.Post, "reset", sandbox: scope).ConfigureAwait(false);
        }
        Baseline.Clear();
    }

    /// <summary>
    /// Moves the emulator's clock forward, for the whole instance and for good. The instance
    /// needs <c>--clock fixed:&lt;RFC 3339 time&gt;</c> or <c>MCLE_CLOCK</c>.
    /// </summary>
    public async Task AdvanceClockAsync(TimeSpan by)
    {
        var before = await AdvanceAsync(0).ConfigureAwait(false);
        var after = await AdvanceAsync((long)by.TotalMilliseconds).ConfigureAwait(false);
        // The real clock ignores the request without saying so. Times are whole seconds, so
        // very short advances cannot be checked.
        if (by.TotalSeconds >= 2 && after - before < (long)by.TotalSeconds - 1)
        {
            throw new McleException("the clock did not move: start the instance with "
                + "--clock fixed:<RFC 3339 time> (or MCLE_CLOCK)");
        }
    }

    private sealed record Clock(long Now);

    private async Task<long> AdvanceAsync(long ms) =>
        (await CallAsync<Clock>(HttpMethod.Post, "clock/advance", new { ms })
            .ConfigureAwait(false)).Now;

    private async Task RememberFaultsAsync() =>
        _faultsBefore ??= await CallAsync<JsonElement>(HttpMethod.Get, "faults")
            .ConfigureAwait(false);

    /// <summary>
    /// Adds fault rules and returns all rules. Rules apply to the whole instance and are removed
    /// again when this client is disposed.
    /// </summary>
    public async Task<IReadOnlyList<Fault>> FaultsAsync(params Fault[] rules)
    {
        if (rules.Length > 0)
        {
            await RememberFaultsAsync().ConfigureAwait(false);
            await SendAsync(HttpMethod.Post, "faults", rules).ConfigureAwait(false);
        }
        return await CallAsync<List<Fault>>(HttpMethod.Get, "faults").ConfigureAwait(false);
    }

    /// <summary>Removes all rules until this client is disposed.</summary>
    public async Task ClearFaultsAsync()
    {
        await RememberFaultsAsync().ConfigureAwait(false);
        await SendAsync(HttpMethod.Delete, "faults").ConfigureAwait(false);
    }

    internal async Task RestoreFaultsAsync()
    {
        if (_faultsBefore is { } before)
        {
            await SendAsync(HttpMethod.Put, "faults", before).ConfigureAwait(false);
            _faultsBefore = null;
        }
    }

    internal sealed record Entry(
        string RequestId, string Cloud, string Service, string Op, string Level, string Plane,
        int Status)
    {
        // MCLE records unknown services and refused options as L0.
        public bool IsGap(Testing.Level level) =>
            Level == "L0" || (level == Testing.Level.L2 && Level == "L1" && Plane == "Data");
    }

    private sealed record Report(List<Entry> Entries);

    internal async Task<List<Entry>> EntriesAsync(string? scope) =>
        (await CallAsync<Report>(HttpMethod.Get, "report?format=json", sandbox: scope)
            .ConfigureAwait(false)).Entries;

    private async Task CollectAsync()
    {
        foreach (var scope in Scopes)
        {
            foreach (var entry in await EntriesAsync(scope).ConfigureAwait(false))
            {
                if (!Baseline.Contains(entry.RequestId))
                {
                    _seen[entry.RequestId] = entry;
                }
            }
        }
    }

    internal static List<Gap> Group(IEnumerable<Entry> entries, Level level) =>
        entries.Where(e => e.IsGap(level))
            .GroupBy(e => (e.Cloud, e.Service, e.Op, e.Level, e.Status))
            .Select(g => new Gap(g.Key.Cloud, g.Key.Service, g.Key.Op, g.Key.Level,
                g.Key.Status, g.Count()))
            .OrderBy(g => g.ToString(), StringComparer.Ordinal)
            .ToList();

    /// <summary>Judged calls that were not emulated at <paramref name="level"/>.</summary>
    public async Task<IReadOnlyList<Gap>> GapsAsync(Level level = Level.L2)
    {
        if (!Enum.IsDefined(level))
        {
            throw new ArgumentOutOfRangeException(nameof(level), level, "level must be L1 or L2");
        }
        await CollectAsync().ConfigureAwait(false);
        return Group(_seen.Values, level);
    }

    /// <summary>
    /// Fails, naming the operations, if a judged call was not emulated at
    /// <paramref name="level"/>. Fails too when no call was recorded, which usually means the
    /// code under test is not talking to this instance or sandbox.
    /// </summary>
    public virtual async Task AssertNoGapsAsync(Level level = Level.L2, bool allowNoCalls = false)
    {
        var found = await GapsAsync(level).ConfigureAwait(false);
        if (found.Count > 0)
        {
            throw new McleAssertionException(
                $"MCLE did not emulate {found.Count} operation(s) at {level}:\n"
                + string.Join('\n', found.Select(g => "  " + g)));
        }
        if (_seen.Count == 0 && !allowNoCalls)
        {
            throw new McleAssertionException(
                "MCLE recorded no calls here, so there is nothing to judge. Check that the code "
                + "under test uses this instance (and, for a sandbox, its access key or the "
                + $"{SandboxHeader} header), or pass allowNoCalls: true.");
        }
    }

    private sealed record Made(string Id, string AccessKey, Dictionary<string, string> Env);

    /// <summary>A new isolated sandbox; dispose it when done.</summary>
    public virtual async Task<McleSandbox> CreateSandboxAsync()
    {
        var made = await CallAsync<Made>(HttpMethod.Post, "sandboxes", new { })
            .ConfigureAwait(false);
        var sandbox = new McleSandbox(this, made.Id, made.AccessKey, made.Env);
        var before = await EntriesAsync(DefaultSandbox).ConfigureAwait(false);
        sandbox.DefaultSandboxBefore(before.Select(e => e.RequestId));
        return sandbox;
    }

    /// <summary>Removes the fault rules this client added. Stopping an instance is separate.</summary>
    public virtual async ValueTask DisposeAsync()
    {
        await RestoreFaultsAsync().ConfigureAwait(false);
        GC.SuppressFinalize(this);
    }

    public void Dispose()
    {
        DisposeAsync().AsTask().GetAwaiter().GetResult();
        GC.SuppressFinalize(this);
    }
}
