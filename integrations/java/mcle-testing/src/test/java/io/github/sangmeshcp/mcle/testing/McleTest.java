package io.github.sangmeshcp.mcle.testing;

import static org.junit.jupiter.api.Assertions.assertDoesNotThrow;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.ByteArrayOutputStream;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.stream.Collectors;
import java.util.zip.ZipEntry;
import java.util.zip.ZipOutputStream;
import org.junit.jupiter.api.AfterAll;
import org.junit.jupiter.api.BeforeAll;
import org.junit.jupiter.api.Test;
import software.amazon.awssdk.core.SdkBytes;
import software.amazon.awssdk.http.urlconnection.UrlConnectionHttpClient;
import software.amazon.awssdk.services.lambda.LambdaClient;
import software.amazon.awssdk.services.ses.SesClient;
import software.amazon.awssdk.services.sqs.SqsClient;

/** Set MCLE_BIN to a built binary (or put mcle on PATH) to run these. */
class McleTest {
    private static McleInstance instance;

    @BeforeAll
    static void start() {
        instance = McleInstance.start(owned());
    }

    @AfterAll
    static void stop() {
        instance.close();
    }

    /** An instance of this run, whatever the surrounding MCLE_ENDPOINT says. */
    static McleInstance.Options owned() {
        Map<String, String> env = new java.util.HashMap<>(System.getenv());
        env.remove("MCLE_ENDPOINT");
        return new McleInstance.Options().environment(env);
    }

    private static String queue(SqsClient sqs, String name) {
        return sqs.createQueue(r -> r.queueName(name)).queueUrl();
    }

    @Test
    void messagesAndRequests() {
        try (McleSandbox mcle = instance.sandbox(); SqsClient sqs = Aws.sqs(mcle)) {
            String url = queue(sqs, "jobs");
            sqs.sendMessage(r -> r.queueUrl(url).messageBody("hello"));
            List<Map<String, Object>> messages =
                    mcle.messages(Filter.all().service("sqs").name("jobs"));
            assertEquals(1, messages.size());
            assertEquals("hello", messages.get(0).get("body"));
            assertEquals(1, sqs.receiveMessage(r -> r.queueUrl(url)).messages().size(),
                    "reading must not consume");
            List<Map<String, Object>> sent = mcle.requests(Filter.all().op("SendMessage"));
            assertEquals(1, sent.size());
            assertEquals("L2", sent.get(0).get("level"));
            assertTrue(mcle.invocations().isEmpty());
            assertTrue(mcle.mailbox().isEmpty());
            mcle.assertNoGaps(Level.L2);
        }
    }

    @Test
    void invocations() throws Exception {
        ByteArrayOutputStream code = new ByteArrayOutputStream();
        try (ZipOutputStream zip = new ZipOutputStream(code)) {
            zip.putNextEntry(new ZipEntry("h.py"));
            zip.write("def handler(event, context):\n    return event\n".getBytes());
        }
        try (McleSandbox mcle = instance.sandbox();
                LambdaClient lambda = Aws.client(
                        LambdaClient.builder().httpClient(UrlConnectionHttpClient.create()), mcle)) {
            lambda.createFunction(r -> r.functionName("echo").runtime("python3.12")
                    .role("arn:aws:iam::000000000000:role/r").handler("h.handler")
                    .code(c -> c.zipFile(SdkBytes.fromByteArray(code.toByteArray()))));
            lambda.invoke(r -> r.functionName("echo")
                    .payload(SdkBytes.fromUtf8String("{\"n\": 1}")));
            List<Map<String, Object>> calls = mcle.invocations(Filter.all().name("echo"));
            assertEquals(1, calls.size());
            assertTrue(String.valueOf(calls.get(0).get("result")).contains("1"));
        }
    }

    @Test
    void mailboxAndReset() {
        try (McleSandbox mcle = instance.sandbox();
                SesClient ses = Aws.client(
                        SesClient.builder().httpClient(UrlConnectionHttpClient.create()), mcle)) {
            ses.verifyEmailIdentity(r -> r.emailAddress("app@example.com"));
            ses.sendEmail(r -> r.source("app@example.com")
                    .destination(d -> d.toAddresses("a@example.net"))
                    .message(m -> m.subject(s -> s.data("Reset"))
                            .body(b -> b.text(t -> t.data("link")))));
            List<Map<String, Object>> mail = mcle.mailbox();
            assertEquals(1, mail.size());
            assertEquals("Reset", mail.get(0).get("subject"));
            mcle.reset();
            assertTrue(mcle.mailbox().isEmpty());
        }
    }

    @Test
    void googleCloudSecretManager() {
        try (McleSandbox mcle = instance.sandbox(); McleSandbox other = instance.sandbox()) {
            Secrets.create(mcle, "gcp-secret");
            assertEquals(List.of("gcp-secret"), Secrets.list(mcle));
            assertEquals(List.of(), Secrets.list(other));
            assertTrue(mcle.requests(Filter.all().cloud("gcp")).size() >= 2);
            mcle.assertNoGaps(Level.L2);
        }
    }

    @Test
    void googleCloudStorage() {
        try (McleSandbox mcle = instance.sandbox()) {
            assertEquals("hello v", Buckets.roundTrip(mcle, "java-bucket"));
            mcle.assertNoGaps(Level.L2);
        }
    }

    @Test
    void parallelSandboxes() {
        ExecutorService pool = Executors.newFixedThreadPool(4);
        try {
            List<CompletableFuture<String>> runs = new ArrayList<>();
            for (int i = 0; i < 4; i++) {
                runs.add(CompletableFuture.supplyAsync(() -> {
                    try (McleSandbox mcle = instance.sandbox(); SqsClient sqs = Aws.sqs(mcle)) {
                        assertTrue(sqs.listQueues().queueUrls().isEmpty());
                        String url = queue(sqs, "same");
                        sqs.sendMessage(r -> r.queueUrl(url).messageBody(mcle.id()));
                        assertEquals(List.of(mcle.id()), mcle.messages().stream()
                                .map(m -> m.get("body")).collect(Collectors.toList()));
                        return mcle.id();
                    }
                }, pool));
            }
            assertEquals(4, runs.stream().map(CompletableFuture::join).distinct().count());
        } finally {
            pool.shutdown();
        }
    }

    @Test
    void gapsFailTheAssertionAndSurviveReset() {
        try (McleSandbox mcle = instance.sandbox(); SqsClient sqs = Aws.sqs(mcle)) {
            queue(sqs, "gone");
            mcle.assertNoGaps(Level.L2);
            Aws.unemulated(mcle);
            mcle.reset();
            assertTrue(sqs.listQueues().queueUrls().isEmpty());
            AssertionError error =
                    assertThrows(AssertionError.class, () -> mcle.assertNoGaps(Level.L1));
            assertTrue(error.getMessage().contains("aws/translate/"), error.getMessage());
            assertTrue(error.getMessage().contains("not implemented, 1 call(s)"));
        }
    }

    @Test
    void noCallsIsAFailure() {
        try (McleSandbox mcle = instance.sandbox()) {
            AssertionError error =
                    assertThrows(AssertionError.class, () -> mcle.assertNoGaps(Level.L2));
            assertTrue(error.getMessage().contains("recorded no calls"));
            mcle.assertNoGaps(Level.L2, true);
        }
    }

    @Test
    void storedOnlyDataOperationsAreGapsAtL2Only() {
        Map<String, String> stored = Map.of("level", "L1", "plane", "Data");
        assertTrue(McleClient.isGap(stored, Level.L2));
        assertFalse(McleClient.isGap(stored, Level.L1));
        assertFalse(McleClient.isGap(Map.of("level", "L1", "plane", "Control"), Level.L2));
    }

    @Test
    void defaultSandboxCallsCountFromTheSandboxOn() {
        // Its own instance: other tests here must not see these calls.
        try (McleInstance own = McleInstance.start(owned())) {
            Aws.unemulatedGcp(own.client());
            try (McleSandbox mcle = own.sandbox()) {
                assertTrue(mcle.gaps(Level.L2).isEmpty());
                Aws.unemulatedGcp(own.client());
                List<Gap> gaps = mcle.gaps(Level.L2);
                assertEquals(1, gaps.size());
                assertEquals("gcp", gaps.get(0).cloud());
                assertEquals(1, gaps.get(0).calls());
            }
        }
    }

    @Test
    void faultsEndWithTheSandbox() {
        try (McleInstance own = McleInstance.start(owned())) {
            try (McleSandbox mcle = own.sandbox(); SqsClient sqs = Aws.sqs(mcle)) {
                mcle.faults(Map.of("service", "sqs",
                        "error", Map.of("code", "Boom", "status", 400)));
                Exception error = assertThrows(Exception.class, () -> sqs.listQueues());
                assertTrue(error.getMessage().contains("Boom")
                        || error.toString().contains("Boom"), error.toString());
                // An injected error is not a gap.
                assertTrue(mcle.gaps(Level.L2).isEmpty());
                mcle.clearFaults();
                assertDoesNotThrow(() -> sqs.listQueues());
            }
            assertTrue(own.client().faults().isEmpty());
        }
    }

    @Test
    void advanceClock() {
        try (McleInstance fixed = McleInstance.start(
                        owned().args("--clock", "fixed:2030-01-01T00:00:00Z"));
                SqsClient sqs = Aws.sqs(fixed.client())) {
            String url = queue(sqs, "later");
            sqs.sendMessage(r -> r.queueUrl(url).messageBody("x").delaySeconds(900));
            assertTrue(sqs.receiveMessage(r -> r.queueUrl(url)).messages().isEmpty());
            fixed.client().advanceClock(Duration.ofMinutes(16));
            assertEquals(1, sqs.receiveMessage(r -> r.queueUrl(url)).messages().size());
        }
    }

    @Test
    void advancingTheRealClockIsRefused() {
        try (McleInstance real = McleInstance.start(owned().args("--clock", "real"))) {
            McleException error = assertThrows(McleException.class,
                    () -> real.client().advanceClock(Duration.ofHours(1)));
            assertTrue(error.getMessage().contains("did not move"));
        }
    }

    @Test
    void envNamesTheSandboxAndTheWireListeners() {
        assertTrue(instance.client().env().get("MCLE_KAFKA_BOOTSTRAP").startsWith("127.0.0.1:"));
        try (McleSandbox mcle = instance.sandbox()) {
            assertEquals(mcle.accessKey(), mcle.env().get("AWS_ACCESS_KEY_ID"));
            assertEquals(mcle.id(), mcle.headers().get("x-mcle-sandbox"));
            assertNotEquals("test", mcle.accessKey());
            assertTrue(mcle.env().containsKey("MCLE_KAFKA_BOOTSTRAP"));
            assertThrows(McleException.class, mcle::sandbox);
        }
    }

    @Test
    void sharedInstance() {
        List<String> warnings = new ArrayList<>();
        McleInstance.Options attach = owned().endpoint(instance.client().url())
                .onWarning(warnings::add);
        try (McleInstance shared = McleInstance.start(attach)) {
            assertFalse(shared.client().owned());
            try (McleSandbox mcle = shared.sandbox(); SqsClient sqs = Aws.sqs(mcle)) {
                queue(sqs, "mine");
                Aws.unemulatedGcp(shared.client());
                mcle.assertNoGaps(Level.L2);
                assertEquals(1, warnings.size());
                assertTrue(warnings.get(0).contains("shared default sandbox"));
            }
        }
        // Closing a shared instance leaves the server running.
        assertDoesNotThrow(() -> instance.client().env());
    }

    @Test
    void endpointVariableAttaches() {
        Map<String, String> env = Map.of("MCLE_ENDPOINT", instance.client().url() + "/");
        try (McleInstance shared =
                McleInstance.start(new McleInstance.Options().environment(env))) {
            assertFalse(shared.client().owned());
            assertEquals(instance.client().url(), shared.client().url());
        }
    }

    @Test
    void startFailuresAreExplained() {
        McleException flags = assertThrows(McleException.class,
                () -> McleInstance.start(owned().args("--iam", "bogus")));
        assertTrue(flags.getMessage().contains("bad --iam"), flags.getMessage());
        McleException missing = assertThrows(McleException.class,
                () -> McleInstance.start(owned().binary("/nonexistent/mcle")));
        assertTrue(missing.getMessage().contains("nonexistent"), missing.getMessage());
        McleException none = assertThrows(McleException.class,
                () -> McleInstance.start(new McleInstance.Options().environment(Map.of())));
        assertTrue(none.getMessage().startsWith("no mcle binary"), none.getMessage());
    }

    @Test
    void jsonNestingIsBounded() {
        String deep = "[".repeat(30_000) + "]".repeat(30_000);
        assertThrows(McleException.class, () -> Json.parse(deep));
        List<Object> cycle = new ArrayList<>();
        cycle.add(cycle);
        assertThrows(McleException.class, () -> Json.write(cycle));
        assertEquals("{\"a\":[1,\"\\\"\\u000a\",true,null]}",
                Json.write(Json.parse(" {\"a\": [1, \"\\\"\\n\", true, null]} ")));
    }
}
