namespace Mcle.Testing;

/// <summary>
/// An xUnit fixture: <c>class OrderTests : IClassFixture&lt;McleFixture&gt;</c>. One instance per
/// fixture, stopped when xUnit disposes it. Derive from it to set <see cref="McleOptions"/>.
/// </summary>
public class McleFixture : IAsyncDisposable, IDisposable
{
    public McleFixture()
        : this(new McleOptions())
    {
    }

    protected McleFixture(McleOptions options) =>
        Instance = McleInstance.StartAsync(options).GetAwaiter().GetResult();

    public McleInstance Instance { get; }

    public McleClient Client => Instance.Client;

    /// <summary>
    /// Set to keep what was created in the default sandbox: it is otherwise reset before each
    /// sandbox on an instance this run started. Needed when tests of one fixture run in parallel.
    /// </summary>
    protected bool KeepDefaultState { get; init; }

    /// <summary>A new sandbox for one test: <c>await using var mcle = ...</c>.</summary>
    public async Task<McleSandbox> CreateSandboxAsync()
    {
        if (Client.Owned && !KeepDefaultState)
        {
            // Clients of clouds other than AWS land in the default sandbox.
            await Client.SendAsync(HttpMethod.Post, "reset", sandbox: McleClient.DefaultSandbox)
                .ConfigureAwait(false);
        }
        return await Client.CreateSandboxAsync().ConfigureAwait(false);
    }

    public async ValueTask DisposeAsync()
    {
        await Instance.DisposeAsync().ConfigureAwait(false);
        GC.SuppressFinalize(this);
    }

    public void Dispose()
    {
        Instance.Dispose();
        GC.SuppressFinalize(this);
    }
}
