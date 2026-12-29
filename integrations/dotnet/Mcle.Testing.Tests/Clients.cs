using System.Net;
using System.Text;
using Amazon.Runtime;
using Amazon.SQS;
using Google.Api.Gax.Grpc;
using Google.Api.Gax.Grpc.Rest;
using Google.Api.Gax.ResourceNames;
using Google.Cloud.SecretManager.V1;
using Grpc.Core;
using Xunit;

namespace Mcle.Testing.Tests;

/// <summary>Cloud SDK clients pointed at a test client's instance or sandbox.</summary>
internal static class Clients
{
    private static readonly HttpClient Http = new(new SocketsHttpHandler { UseProxy = false });

    public static BasicAWSCredentials Credentials(McleClient mcle) =>
        new(mcle.AccessKey, mcle.SecretAccessKey);

    public static AmazonSQSClient Sqs(McleClient mcle) => new(Credentials(mcle),
        new AmazonSQSConfig { ServiceURL = mcle.Url, AuthenticationRegion = mcle.Region });

    /// <summary>A call to a service MCLE does not implement.</summary>
    public static async Task Unemulated(McleClient mcle)
    {
        using var request = new HttpRequestMessage(HttpMethod.Post, mcle.Url + "/")
        {
            Content = new StringContent("{}", Encoding.UTF8, "application/x-amz-json-1.1"),
        };
        request.Headers.TryAddWithoutValidation("authorization",
            $"AWS4-HMAC-SHA256 Credential={mcle.AccessKey}/20300101/us-east-1/translate/aws4_request, "
            + "SignedHeaders=host, Signature=0");
        request.Headers.Add("x-amz-target", "AWSShineFrontendService_20170701.ListTerminologies");
        using var response = await Http.SendAsync(request);
        Assert.Equal(HttpStatusCode.NotImplemented, response.StatusCode);
    }

    /// <summary>A Google Cloud call to an unknown path, with no sandbox header.</summary>
    public static async Task UnemulatedGcp(McleClient mcle)
    {
        using var request = new HttpRequestMessage(HttpMethod.Get, mcle.Url + "/v1/nothing");
        request.Headers.Add("x-mcle-cloud", "gcp");
        using var response = await Http.SendAsync(request);
    }

    // The Google Cloud SDK over REST, which routes to a sandbox by header.
    private static SecretManagerServiceClient Secrets(McleClient mcle) =>
        new SecretManagerServiceClientBuilder
        {
            Endpoint = mcle.Url,
            ChannelCredentials = ChannelCredentials.Insecure,
            GrpcAdapter = RestGrpcAdapter.Default,
        }.Build();

    private static CallSettings Settings(McleClient mcle)
    {
        CallSettings settings = CallSettings.FromExpiration(
            Google.Api.Gax.Expiration.FromTimeout(TimeSpan.FromSeconds(30)));
        foreach (var (name, value) in mcle.Headers)
        {
            settings = settings.WithHeader(name, value);
        }
        return settings;
    }

    public static void CreateSecret(McleClient mcle, string id) => Secrets(mcle).CreateSecret(
        new CreateSecretRequest
        {
            ParentAsProjectName = ProjectName.FromProject("mcle-project"),
            SecretId = id,
            Secret = new Secret
            {
                Replication = new Replication { Automatic = new Replication.Types.Automatic() },
            },
        },
        Settings(mcle));

    public static List<string> ListSecrets(McleClient mcle) => Secrets(mcle)
        .ListSecrets(new ListSecretsRequest
        {
            ParentAsProjectName = ProjectName.FromProject("mcle-project"),
        }, Settings(mcle))
        .Select(s => s.SecretName.SecretId)
        .ToList();
}
