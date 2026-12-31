using System.Diagnostics;
using System.IO.Compression;
using System.Net.Sockets;
using System.Text.Json;
using Amazon.Lambda;
using Amazon.Lambda.Model;
using Amazon.SimpleEmail;
using Amazon.SimpleEmail.Model;
using Amazon.SQS.Model;
using Xunit;
using Environment = System.Environment;

namespace Mcle.Testing.Tests;

// Set MCLE_BIN to a built binary (or put mcle on PATH) to run these.

/// <summary>Instances of this run, whatever the surrounding MCLE_ENDPOINT says.</summary>
public sealed class OwnedFixture : McleFixture
{
    public OwnedFixture()
        : base(Options())
    {
    }

    public static McleOptions Options(params string[] args) => new()
    {
        Args = args,
        Environment = System.Environment.GetEnvironmentVariables().Keys.Cast<string>()
            .Where(k => k != "MCLE_ENDPOINT")
            .ToDictionary(k => k, k => System.Environment.GetEnvironmentVariable(k)!),
    };
}

public class McleTests : IClassFixture<OwnedFixture>
{
    private readonly OwnedFixture _fixture;

    public McleTests(OwnedFixture fixture) => _fixture = fixture;

    [Fact]
    public async Task MessagesAndRequests()
    {
        await using var mcle = await _fixture.CreateSandboxAsync();
        using var sqs = Clients.Sqs(mcle);
        var queue = (await sqs.CreateQueueAsync("jobs")).QueueUrl;
        await sqs.SendMessageAsync(queue, "hello");

        var message = Assert.Single(await mcle.MessagesAsync(
            new Filter { Service = "sqs", Name = "jobs" }));
        Assert.Equal("hello", message.Body);
        var received = await sqs.ReceiveMessageAsync(queue);
        Assert.Single(received.Messages); // reading must not consume
        Assert.Equal("L2", Assert.Single(
            await mcle.RequestsAsync(new Filter { Op = "SendMessage" })).Level);
        Assert.Empty(await mcle.InvocationsAsync());
        Assert.Empty(await mcle.MailboxAsync());
        await mcle.AssertNoGapsAsync(Level.L2);
    }

    [Fact]
    public async Task Invocations()
    {
        using var code = new MemoryStream();
        using (var zip = new ZipArchive(code, ZipArchiveMode.Create, leaveOpen: true))
        {
            using var writer = new StreamWriter(zip.CreateEntry("h.py").Open());
            writer.Write("def handler(event, context):\n    return event\n");
        }
        await using var mcle = await _fixture.CreateSandboxAsync();
        using var lambda = new AmazonLambdaClient(Clients.Credentials(mcle),
            new AmazonLambdaConfig { ServiceURL = mcle.Url, AuthenticationRegion = mcle.Region });
        code.Position = 0;
        await lambda.CreateFunctionAsync(new CreateFunctionRequest
        {
            FunctionName = "echo",
            Runtime = "python3.12",
            Role = "arn:aws:iam::000000000000:role/r",
            Handler = "h.handler",
            Code = new FunctionCode { ZipFile = code },
        });
        await lambda.InvokeAsync(new InvokeRequest { FunctionName = "echo", Payload = "{\"n\": 1}" });

        var call = Assert.Single(await mcle.InvocationsAsync(new Filter { Name = "echo" }));
        Assert.Contains("1", call.Result.ToString());
    }

    [Fact]
    public async Task MailboxAndReset()
    {
        await using var mcle = await _fixture.CreateSandboxAsync();
        using var ses = new AmazonSimpleEmailServiceClient(Clients.Credentials(mcle),
            new AmazonSimpleEmailServiceConfig
            {
                ServiceURL = mcle.Url,
                AuthenticationRegion = mcle.Region,
            });
        await ses.VerifyEmailIdentityAsync(
            new VerifyEmailIdentityRequest { EmailAddress = "app@example.com" });
        await ses.SendEmailAsync(new SendEmailRequest
        {
            Source = "app@example.com",
            Destination = new Destination { ToAddresses = new List<string> { "a@example.net" } },
            Message = new Amazon.SimpleEmail.Model.Message
            {
                Subject = new Content("Reset"),
                Body = new Body { Text = new Content("link") },
            },
        });
        var mail = Assert.Single(await mcle.MailboxAsync());
        Assert.Equal("Reset", mail.GetProperty("subject").GetString());
        await mcle.ResetAsync();
        Assert.Empty(await mcle.MailboxAsync());
    }

    [Fact]
    public async Task GoogleCloudSecretManager()
    {
        await using var mcle = await _fixture.CreateSandboxAsync();
        await using var other = await _fixture.Instance.CreateSandboxAsync();
        Clients.CreateSecret(mcle, "gcp-secret");
        Assert.Equal(new[] { "gcp-secret" }, Clients.ListSecrets(mcle));
        Assert.Empty(Clients.ListSecrets(other));
        Assert.NotEmpty(await mcle.RequestsAsync(new Filter { Cloud = "gcp" }));
        await mcle.AssertNoGapsAsync();
    }

    [Fact]
    public async Task ParallelSandboxes()
    {
        var ids = await Task.WhenAll(Enumerable.Range(0, 4).Select(_ => Task.Run(async () =>
        {
            await using var mcle = await _fixture.Instance.CreateSandboxAsync();
            using var sqs = Clients.Sqs(mcle);
            Assert.Empty((await sqs.ListQueuesAsync(new ListQueuesRequest())).QueueUrls ?? new());
            var queue = (await sqs.CreateQueueAsync("same")).QueueUrl;
            await sqs.SendMessageAsync(queue, mcle.Id);
            Assert.Equal(mcle.Id, Assert.Single(await mcle.MessagesAsync()).Body);
            return mcle.Id;
        })));
        Assert.Equal(4, ids.Distinct().Count());
    }

    [Fact]
    public async Task GapsFailTheAssertionAndSurviveReset()
    {
        await using var mcle = await _fixture.CreateSandboxAsync();
        using var sqs = Clients.Sqs(mcle);
        await sqs.CreateQueueAsync("gone");
        await mcle.AssertNoGapsAsync();
        await Clients.Unemulated(mcle);
        await mcle.ResetAsync();
        Assert.Empty((await sqs.ListQueuesAsync(new ListQueuesRequest())).QueueUrls ?? new());
        var error = await Assert.ThrowsAsync<McleAssertionException>(
            () => mcle.AssertNoGapsAsync(Level.L1));
        Assert.Contains("aws/translate/", error.Message);
        Assert.Contains("not implemented, 1 call(s)", error.Message);
        await Assert.ThrowsAsync<ArgumentOutOfRangeException>(() => mcle.GapsAsync((Level)3));
    }

    [Fact]
    public async Task NoCallsIsAFailure()
    {
        await using var mcle = await _fixture.CreateSandboxAsync();
        var error = await Assert.ThrowsAsync<McleAssertionException>(
            () => mcle.AssertNoGapsAsync());
        Assert.Contains("recorded no calls", error.Message);
        await mcle.AssertNoGapsAsync(allowNoCalls: true);
    }

    [Fact]
    public async Task DefaultSandboxCallsCountFromTheSandboxOn()
    {
        // Its own instance: other tests must not see these calls.
        await using var own = await McleInstance.StartAsync(OwnedFixture.Options());
        await Clients.UnemulatedGcp(own.Client);
        await using var mcle = await own.CreateSandboxAsync();
        Assert.Empty(await mcle.GapsAsync());
        await Clients.UnemulatedGcp(own.Client);
        var gap = Assert.Single(await mcle.GapsAsync());
        Assert.Equal(("gcp", 1), (gap.Cloud, gap.Calls));
    }

    [Fact]
    public async Task FaultsEndWithTheSandbox()
    {
        await using var own = await McleInstance.StartAsync(OwnedFixture.Options());
        await using (var mcle = await own.CreateSandboxAsync())
        {
            using var sqs = Clients.Sqs(mcle);
            await mcle.FaultsAsync(new Fault { Service = "sqs", Error = new FaultError("Boom", 400) });
            var error = await Assert.ThrowsAnyAsync<Exception>(
                () => sqs.ListQueuesAsync(new ListQueuesRequest()));
            Assert.Contains("Boom", error.ToString());
            // An injected error is not a gap.
            Assert.Empty(await mcle.GapsAsync());
            await mcle.ClearFaultsAsync();
            await sqs.ListQueuesAsync(new ListQueuesRequest());
        }
        Assert.Empty(await own.Client.FaultsAsync());
    }

    [Fact]
    public async Task AdvanceClock()
    {
        await using var own = await McleInstance.StartAsync(
            OwnedFixture.Options("--clock", "fixed:2030-01-01T00:00:00Z"));
        using var sqs = Clients.Sqs(own.Client);
        var queue = (await sqs.CreateQueueAsync("later")).QueueUrl;
        await sqs.SendMessageAsync(new SendMessageRequest
        {
            QueueUrl = queue,
            MessageBody = "x",
            DelaySeconds = 900,
        });
        Assert.Empty((await sqs.ReceiveMessageAsync(queue)).Messages ?? new());
        await own.Client.AdvanceClockAsync(TimeSpan.FromMinutes(16));
        Assert.Single((await sqs.ReceiveMessageAsync(queue)).Messages);
    }

    [Fact]
    public async Task AdvancingTheRealClockIsRefused()
    {
        await using var own = await McleInstance.StartAsync(
            OwnedFixture.Options("--clock", "real"));
        var error = await Assert.ThrowsAsync<McleException>(
            () => own.Client.AdvanceClockAsync(TimeSpan.FromHours(1)));
        Assert.Contains("did not move", error.Message);
    }

    [Fact]
    public async Task SharedInstance()
    {
        var warnings = new List<string>();
        await using (var shared = await McleInstance.StartAsync(OwnedFixture.Options() with
        {
            Endpoint = _fixture.Client.Url,
            OnWarning = warnings.Add,
        }))
        {
            Assert.False(shared.Client.Owned);
            await using var mcle = await shared.CreateSandboxAsync();
            using var sqs = Clients.Sqs(mcle);
            await sqs.CreateQueueAsync("mine");
            await Clients.UnemulatedGcp(shared.Client);
            await mcle.AssertNoGapsAsync();
            Assert.Contains("shared default sandbox", Assert.Single(warnings));
        }
        // Disposing a shared instance leaves the server running.
        await _fixture.Client.EnvAsync();
    }

    [Fact]
    public async Task EndpointVariableAttaches()
    {
        await using var shared = await McleInstance.StartAsync(new McleOptions
        {
            Environment = new Dictionary<string, string>
            {
                ["MCLE_ENDPOINT"] = _fixture.Client.Url + "/",
            },
        });
        Assert.Equal((false, _fixture.Client.Url), (shared.Client.Owned, shared.Client.Url));
    }

    [Fact]
    public async Task StartFailuresAreExplained()
    {
        var flags = await Assert.ThrowsAsync<McleException>(
            () => McleInstance.StartAsync(OwnedFixture.Options("--iam", "bogus")));
        Assert.Contains("bad --iam", flags.Message);
        var missing = await Assert.ThrowsAsync<McleException>(() => McleInstance.StartAsync(
            OwnedFixture.Options() with { Binary = "/nonexistent/mcle" }));
        Assert.Contains("nonexistent", missing.Message);
        var none = await Assert.ThrowsAsync<McleException>(() => McleInstance.StartAsync(
            new McleOptions { Environment = new Dictionary<string, string>() }));
        Assert.StartsWith("no mcle binary", none.Message);
    }
}

// The only class that changes the process environment; xUnit runs other classes beside it,
// so it reads nothing that they read.
public class EnvironmentTests
{
    [Fact]
    public async Task ApplyEnvSetsAndRestores()
    {
        await using var own = await McleInstance.StartAsync(OwnedFixture.Options());
        await using var mcle = await own.CreateSandboxAsync();
        Environment.SetEnvironmentVariable("AWS_ENDPOINT_URL_SQS", "http://elsewhere.invalid");
        using (await mcle.ApplyEnvAsync())
        {
            Assert.Null(Environment.GetEnvironmentVariable("AWS_ENDPOINT_URL_SQS"));
            Assert.Equal(mcle.AccessKey, Environment.GetEnvironmentVariable("AWS_ACCESS_KEY_ID"));
            Assert.StartsWith("127.0.0.1:",
                Environment.GetEnvironmentVariable("MCLE_KAFKA_BOOTSTRAP"));
            Assert.Equal(mcle.Id, mcle.Headers["x-mcle-sandbox"]);
        }
        Assert.Equal("http://elsewhere.invalid",
            Environment.GetEnvironmentVariable("AWS_ENDPOINT_URL_SQS"));
        Environment.SetEnvironmentVariable("AWS_ENDPOINT_URL_SQS", null);
        await Assert.ThrowsAsync<McleException>(() => mcle.CreateSandboxAsync());
    }
}

/// <summary>The server must not outlive the test run, however the run ends.</summary>
public class ProcessCleanupTests
{
    private static bool Listening(string url)
    {
        try
        {
            using var socket = new TcpClient("127.0.0.1", new Uri(url).Port);
            return true;
        }
        catch (SocketException)
        {
            return false;
        }
    }

    [Fact]
    public async Task DisposeStopsTheServer()
    {
        var fixture = new OwnedFixture();
        var url = fixture.Client.Url;
        Assert.True(Listening(url));
        await fixture.DisposeAsync();
        Assert.False(Listening(url));
        fixture.Dispose();
    }

    [Theory]
    [InlineData("exit")]
    [InlineData("TERM")]
    [InlineData("INT")]
    [InlineData("KILL")]
    public async Task StopsWithTheTestProcess(string end)
    {
        var start = new ProcessStartInfo("dotnet") { RedirectStandardOutput = true };
        start.ArgumentList.Add(Path.Combine(AppContext.BaseDirectory, "Mcle.Testing.TestHost.dll"));
        if (end == "exit")
        {
            start.ArgumentList.Add("return");
        }
        using var host = Process.Start(start)!;
        string url;
        try
        {
            var line = await host.StandardOutput.ReadLineAsync().WaitAsync(TimeSpan.FromSeconds(60));
            Assert.StartsWith("url=", line);
            url = line![4..];
            if (end != "exit")
            {
                using var kill = Process.Start("kill", new[] { "-" + end, host.Id.ToString() });
                kill.WaitForExit();
            }
            Assert.True(host.WaitForExit(TimeSpan.FromSeconds(30)));
        }
        finally
        {
            if (!host.HasExited)
            {
                host.Kill();
            }
        }
        for (var i = 0; i < 200 && Listening(url); i++)
        {
            await Task.Delay(50);
        }
        Assert.False(Listening(url), "mcle is still listening at " + url);
    }
}
