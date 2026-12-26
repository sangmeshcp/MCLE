package io.github.sangmeshcp.mcle.testing;

import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.BufferedReader;
import java.io.IOException;
import java.io.InputStreamReader;
import java.net.InetSocketAddress;
import java.net.Socket;
import java.net.URI;
import java.util.concurrent.TimeUnit;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.ValueSource;

/** The server must not outlive the test run, however the run ends. */
class ProcessCleanupTest {
    /** Starts an instance, prints its URL and waits to be killed, or exits without closing. */
    public static final class Child {
        public static void main(String[] args) throws Exception {
            McleInstance instance = McleInstance.start(McleTest.owned());
            System.out.println("url=" + instance.client().url());
            System.out.flush();
            if (args.length == 0) {
                Thread.sleep(60_000);
            }
        }
    }

    private static boolean listening(String url) {
        try (Socket socket = new Socket()) {
            socket.connect(new InetSocketAddress("127.0.0.1", URI.create(url).getPort()), 500);
            return true;
        } catch (IOException e) {
            return false;
        }
    }

    private static void assertStops(String url) throws InterruptedException {
        for (int i = 0; i < 200 && listening(url); i++) {
            Thread.sleep(50);
        }
        assertFalse(listening(url), "mcle is still listening at " + url);
    }

    @Test
    void closeStopsTheServer() throws Exception {
        McleInstance instance = McleInstance.start(McleTest.owned());
        String url = instance.client().url();
        assertTrue(listening(url));
        instance.close();
        assertFalse(listening(url));
        instance.close();
    }

    @ParameterizedTest
    @ValueSource(strings = {"exit", "term", "kill"})
    void stopsWithTheJvm(String end) throws Exception {
        String java = System.getProperty("java.home") + "/bin/java";
        ProcessBuilder builder = new ProcessBuilder(java, "-cp",
                System.getProperty("java.class.path"), Child.class.getName());
        if (end.equals("exit")) {
            builder.command().add("return");
        }
        Process child = builder.redirectError(ProcessBuilder.Redirect.DISCARD).start();
        String url = null;
        try (BufferedReader out =
                new BufferedReader(new InputStreamReader(child.getInputStream()))) {
            for (String line = out.readLine(); line != null && url == null; line = out.readLine()) {
                url = line.startsWith("url=") ? line.substring(4) : null;
                if (url != null) {
                    break;
                }
            }
            assertTrue(url != null, "the child did not start mcle");
            if (end.equals("term")) {
                child.destroy();
            } else if (end.equals("kill")) {
                child.destroyForcibly();
            }
            assertTrue(child.waitFor(30, TimeUnit.SECONDS));
        } finally {
            child.destroyForcibly();
        }
        assertStops(url);
    }
}
