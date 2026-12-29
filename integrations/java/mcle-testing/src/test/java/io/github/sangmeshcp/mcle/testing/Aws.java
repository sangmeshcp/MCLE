package io.github.sangmeshcp.mcle.testing;

import java.net.URI;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import software.amazon.awssdk.auth.credentials.AwsBasicCredentials;
import software.amazon.awssdk.auth.credentials.StaticCredentialsProvider;
import software.amazon.awssdk.awscore.client.builder.AwsClientBuilder;
import software.amazon.awssdk.http.urlconnection.UrlConnectionHttpClient;
import software.amazon.awssdk.regions.Region;
import software.amazon.awssdk.services.sqs.SqsClient;

/** AWS SDK clients pointed at a test client's instance or sandbox. */
final class Aws {
    private static final HttpClient HTTP =
            HttpClient.newBuilder().proxy(HttpClient.Builder.NO_PROXY).build();

    static <B extends AwsClientBuilder<B, C>, C> C client(B builder, McleClient mcle) {
        return builder.endpointOverride(URI.create(mcle.url()))
                .region(Region.of(mcle.region()))
                .credentialsProvider(StaticCredentialsProvider.create(
                        AwsBasicCredentials.create(mcle.accessKey(), mcle.secretAccessKey())))
                .build();
    }

    static SqsClient sqs(McleClient mcle) {
        return client(SqsClient.builder().httpClient(UrlConnectionHttpClient.create()), mcle);
    }

    /** A call to a service MCLE does not implement. */
    static void unemulated(McleClient mcle) {
        send(HttpRequest.newBuilder(URI.create(mcle.url() + "/"))
                .header("authorization", "AWS4-HMAC-SHA256 Credential=" + mcle.accessKey()
                        + "/20300101/us-east-1/translate/aws4_request, SignedHeaders=host, "
                        + "Signature=0")
                .header("content-type", "application/x-amz-json-1.1")
                .header("x-amz-target", "AWSShineFrontendService_20170701.ListTerminologies")
                .POST(HttpRequest.BodyPublishers.ofString("{}")), 501);
    }

    /** A Google Cloud call to an unknown path, with no sandbox header. */
    static void unemulatedGcp(McleClient mcle) {
        send(HttpRequest.newBuilder(URI.create(mcle.url() + "/v1/nothing"))
                .header("x-mcle-cloud", "gcp"), 0);
    }

    private static void send(HttpRequest.Builder request, int expected) {
        try {
            int status = HTTP.send(request.build(), HttpResponse.BodyHandlers.discarding())
                    .statusCode();
            if (expected != 0 && status != expected) {
                throw new AssertionError("expected " + expected + ", got " + status);
            }
        } catch (java.io.IOException | InterruptedException e) {
            throw new AssertionError(e);
        }
    }
}
