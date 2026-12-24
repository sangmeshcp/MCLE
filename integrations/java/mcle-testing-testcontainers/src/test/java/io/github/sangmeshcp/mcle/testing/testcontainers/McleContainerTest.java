package io.github.sangmeshcp.mcle.testing.testcontainers;

import static org.junit.jupiter.api.Assumptions.assumeTrue;

import io.github.sangmeshcp.mcle.testing.Level;
import io.github.sangmeshcp.mcle.testing.McleClient;
import java.net.URI;
import org.junit.jupiter.api.Test;
import software.amazon.awssdk.auth.credentials.AwsBasicCredentials;
import software.amazon.awssdk.auth.credentials.StaticCredentialsProvider;
import software.amazon.awssdk.http.urlconnection.UrlConnectionHttpClient;
import software.amazon.awssdk.regions.Region;
import software.amazon.awssdk.services.sqs.SqsClient;

/** Needs Docker and {@code MCLE_IMAGE} built from this repository. */
class McleContainerTest {
    @Test
    void container() {
        String image = System.getenv("MCLE_IMAGE");
        assumeTrue(image != null && !image.isEmpty(), "set MCLE_IMAGE to run");
        try (McleContainer container = new McleContainer(image)) {
            container.start();
            McleClient client = container.client();
            try (SqsClient sqs = SqsClient.builder()
                    .endpointOverride(URI.create(client.url()))
                    .region(Region.US_EAST_1)
                    .credentialsProvider(StaticCredentialsProvider.create(
                            AwsBasicCredentials.create("test", "test")))
                    .httpClient(UrlConnectionHttpClient.create())
                    .build()) {
                sqs.createQueue(r -> r.queueName("in-a-container"));
            }
            client.assertNoGaps(Level.L2);
        }
    }
}
