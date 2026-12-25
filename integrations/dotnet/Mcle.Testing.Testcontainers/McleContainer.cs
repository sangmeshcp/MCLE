using System.Net;
using System.Net.Sockets;
using DotNet.Testcontainers.Builders;
using DotNet.Testcontainers.Containers;

namespace Mcle.Testing.Testcontainers;

/// <summary>
/// MCLE in a container, with its HTTP port on the same number inside and outside so that URLs it
/// generates work from the host. Wire protocol ports are not published.
/// </summary>
public sealed class McleContainer : IAsyncDisposable
{
    private readonly IContainer _container;

    private McleContainer(IContainer container, McleClient client)
    {
        _container = container;
        Client = client;
    }

    /// <summary>A client of the whole container.</summary>
    public McleClient Client { get; }

    /// <param name="image">An image built from this repository.</param>
    /// <param name="args">Extra <c>mcle start</c> flags.</param>
    public static async Task<McleContainer> StartAsync(string image, params string[] args)
    {
        var port = FreePort();
        var container = new ContainerBuilder(image)
            .WithCommand(new[] { "start", "--port", port.ToString() }.Concat(args).ToArray())
            .WithEnvironment("MCLE_ENDPOINT", $"http://localhost:{port}")
            .WithPortBinding(port, port)
            .WithWaitStrategy(Wait.ForUnixContainer().UntilHttpRequestIsSucceeded(
                request => request.ForPath("/_mcle/ready").ForPort((ushort)port),
                wait => wait.WithTimeout(TimeSpan.FromMinutes(1))))
            .Build();
        try
        {
            await container.StartAsync().ConfigureAwait(false);
            var client = await McleClient
                .ConnectAsync($"http://{container.Hostname}:{port}", owned: true)
                .ConfigureAwait(false);
            return new McleContainer(container, client);
        }
        catch
        {
            await container.DisposeAsync().ConfigureAwait(false);
            throw;
        }
    }

    private static int FreePort()
    {
        var listener = new TcpListener(IPAddress.Any, 0);
        listener.Start();
        var port = ((IPEndPoint)listener.LocalEndpoint).Port;
        listener.Stop();
        return port;
    }

    public async ValueTask DisposeAsync()
    {
        await Client.DisposeAsync().ConfigureAwait(false);
        await _container.DisposeAsync().ConfigureAwait(false);
    }
}
