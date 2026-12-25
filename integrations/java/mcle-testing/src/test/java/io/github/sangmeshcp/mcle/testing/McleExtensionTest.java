package io.github.sangmeshcp.mcle.testing;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotEquals;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.util.HashSet;
import java.util.List;
import java.util.Set;
import org.junit.jupiter.api.BeforeEach;
import org.junit.jupiter.api.RepeatedTest;
import org.junit.jupiter.api.extension.ExtendWith;
import software.amazon.awssdk.services.sqs.SqsClient;

@ExtendWith(McleExtension.class)
class McleExtensionTest {
    private static final Set<String> SEEN = new HashSet<>();

    private McleSandbox before;

    @BeforeEach
    void remember(McleSandbox mcle) {
        before = mcle;
    }

    @RepeatedTest(2)
    void eachTestStartsEmpty(McleSandbox mcle, McleInstance instance, McleClient client) {
        assertSame(before, mcle);
        assertSame(instance.client(), client);
        assertTrue(SEEN.add(mcle.id()));
        // With MCLE_ENDPOINT the default sandbox is shared and is not reset.
        if (client.owned()) {
            assertEquals(List.of(), Secrets.list(client));
        }
        assertNotEquals("test", mcle.accessKey());
        try (SqsClient sqs = Aws.sqs(mcle)) {
            assertTrue(sqs.listQueues().queueUrls().isEmpty());
            sqs.createQueue(r -> r.queueName("same"));
        }
        if (client.owned()) {
            // Left in the default sandbox, for the next repetition to find gone.
            Secrets.create(client, "left-behind");
        }
        mcle.assertNoGaps(Level.L2);
    }
}
