using Amazon.Runtime;
using Amazon.SQS;
using Xunit;

namespace Mcle.Testing.Testcontainers.Tests;

/// <summary>Needs Docker and MCLE_IMAGE built from this repository.</summary>
public class McleContainerTests
{
    private sealed class DockerFactAttribute : FactAttribute
    {
        public DockerFactAttribute()
        {
            if (string.IsNullOrEmpty(Environment.GetEnvironmentVariable("MCLE_IMAGE")))
            {
                Skip = "set MCLE_IMAGE to run";
            }
        }
    }

    [DockerFact]
    public async Task Container()
    {
        await using var container = await McleContainer.StartAsync(
            Environment.GetEnvironmentVariable("MCLE_IMAGE")!);
        var client = container.Client;
        using var sqs = new AmazonSQSClient(
            new BasicAWSCredentials(client.AccessKey, client.SecretAccessKey),
            new AmazonSQSConfig { ServiceURL = client.Url, AuthenticationRegion = client.Region });
        await sqs.CreateQueueAsync("in-a-container");
        await client.AssertNoGapsAsync();
    }
}
