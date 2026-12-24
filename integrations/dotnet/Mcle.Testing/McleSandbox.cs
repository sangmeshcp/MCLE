namespace Mcle.Testing;

/// <summary>One sandbox of an instance, deleted when disposed.</summary>
/// <remarks>
/// AWS clients using <see cref="McleClient.AccessKey"/> land in it. Other clouds' clients must
/// send <see cref="McleClient.Headers"/>; on an instance this run owns, their calls in the
/// default sandbox made after this sandbox was created are read and judged as well, which
/// includes the calls of tests running at the same time.
/// </remarks>
public sealed class McleSandbox : McleClient
{
    private readonly string _accessKey;
    private readonly IReadOnlyDictionary<string, string> _env;
    private HashSet<string> _defaultBefore = new();
    private bool _disposed;

    internal McleSandbox(McleClient parent, string id, string accessKey,
        IReadOnlyDictionary<string, string> env)
        : base(parent.Url, parent.Owned, parent.CaPath, parent.Wire, parent.Warn)
    {
        Id = id;
        _accessKey = accessKey;
        _env = env;
        Scopes = new List<string?> { id };
        if (Owned)
        {
            Scopes.Add(DefaultSandbox);
        }
    }

    internal void DefaultSandboxBefore(IEnumerable<string> requestIds)
    {
        _defaultBefore = requestIds.ToHashSet();
        if (Owned)
        {
            Baseline = _defaultBefore.ToHashSet();
        }
    }

    public string Id { get; }

    public override string AccessKey => _accessKey;

    public override IReadOnlyDictionary<string, string> Headers =>
        new Dictionary<string, string> { [SandboxHeader] = Id };

    public override Task<IReadOnlyDictionary<string, string>> EnvAsync() =>
        Task.FromResult(WithWire(_env));

    public override async Task AssertNoGapsAsync(Level level = Level.L2, bool allowNoCalls = false)
    {
        if (!Owned)
        {
            var entries = await EntriesAsync(DefaultSandbox).ConfigureAwait(false);
            var stray = Group(entries.Where(e => !_defaultBefore.Contains(e.RequestId)), level);
            if (stray.Count > 0)
            {
                Warn("gaps in the shared default sandbox, which may or may not be this test's: "
                    + string.Join("; ", stray));
            }
        }
        await base.AssertNoGapsAsync(level, allowNoCalls).ConfigureAwait(false);
    }

    /// <summary>Sandboxes do not nest.</summary>
    public override Task<McleSandbox> CreateSandboxAsync() => throw new McleException(
        "sandboxes do not nest; call CreateSandboxAsync on the instance client");

    public override async ValueTask DisposeAsync()
    {
        if (_disposed)
        {
            return;
        }
        _disposed = true;
        await RestoreFaultsAsync().ConfigureAwait(false);
        await SendAsync(HttpMethod.Delete, "sandboxes/" + Id).ConfigureAwait(false);
    }
}
