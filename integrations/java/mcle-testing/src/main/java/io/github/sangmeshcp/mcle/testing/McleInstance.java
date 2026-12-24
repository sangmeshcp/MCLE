package io.github.sangmeshcp.mcle.testing;

import java.io.File;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.time.Duration;
import java.util.ArrayList;
import java.util.Comparator;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.TimeUnit;
import java.util.function.Consumer;
import java.util.stream.Stream;

/**
 * One MCLE server: a process this JVM runs, or a shared one.
 *
 * <p>The process is stopped by {@link #close()}, and also when this JVM ends in any way,
 * including being killed. Linux and macOS only.
 */
public final class McleInstance implements AutoCloseable {
    /*
     * Runs mcle under a shell that watches its standard input, a pipe from this JVM. The pipe
     * closes on close() and when the JVM dies, however it dies; the shell then stops mcle and
     * removes the temporary directory.
     */
    private static final String WATCHDOG = String.join("\n",
            "log=$1 dir=$2",
            "shift 2",
            "\"$@\" >\"$log\" 2>&1 </dev/null &",
            "pid=$!",
            "trap 'kill \"$pid\" 2>/dev/null' INT TERM HUP",
            "exec 3<&0",
            "{",
            "  cat <&3",
            // mcle has already gone when it failed to start: leave its log for the caller to read.
            "  kill \"$pid\" || sleep 5",
            "  n=0",
            "  while kill -0 \"$pid\"; do",
            "    n=$((n + 1))",
            "    [ \"$n\" -lt 100 ] || kill -9 \"$pid\"",
            "    sleep 0.1",
            "  done",
            "  rm -rf -- \"$dir\"",
            "} >/dev/null 2>&1 &",
            "exec 3<&-",
            "wait \"$pid\"",
            "status=$?",
            "while kill -0 \"$pid\" 2>/dev/null; do",
            "  wait \"$pid\"",
            "  status=$?",
            "done",
            "exit \"$status\"");

    /** How to start an instance. Unset values come from the environment. */
    public static final class Options {
        private String binary;
        private String endpoint;
        private final List<String> args = new ArrayList<>();
        private Map<String, String> environment = System.getenv();
        private Consumer<String> warnings =
                message -> System.err.println("mcle: warning: " + message);

        /** The mcle binary, overriding {@code MCLE_BIN} and {@code PATH}. */
        public Options binary(String path) {
            binary = path;
            return this;
        }

        /** A running server to share, overriding {@code MCLE_ENDPOINT}. */
        public Options endpoint(String url) {
            endpoint = url;
            return this;
        }

        /** Extra {@code mcle start} flags, such as {@code "--iam", "enforce"}. */
        public Options args(String... flags) {
            args.addAll(List.of(flags));
            return this;
        }

        /** The environment to read settings from and to give the process. */
        public Options environment(Map<String, String> env) {
            environment = Map.copyOf(env);
            return this;
        }

        /** Where warnings go; standard error by default. */
        public Options onWarning(Consumer<String> sink) {
            warnings = sink;
            return this;
        }

        Object key() {
            return java.util.Arrays.asList(binary, endpoint, List.copyOf(args), environment);
        }
    }

    private final McleClient client;
    private final Process process;
    private final Path dir;
    private boolean closed;

    private McleInstance(McleClient client, Process process, Path dir) {
        this.client = client;
        this.process = process;
        this.dir = dir;
    }

    /** Attaches to {@code MCLE_ENDPOINT} if set, and otherwise runs {@code mcle start}. */
    public static McleInstance start() {
        return start(new Options());
    }

    public static McleInstance start(Options options) {
        String endpoint = options.endpoint != null
                ? options.endpoint
                : options.environment.get("MCLE_ENDPOINT");
        if (endpoint != null && !endpoint.isEmpty()) {
            McleClient shared =
                    new McleClient(endpoint, false, null, Map.of(), options.warnings);
            shared.call("GET", "ready", null, null, null);
            return new McleInstance(shared, null, null);
        }
        return run(options);
    }

    private static String findBinary(Options options) {
        if (options.binary != null) {
            return options.binary;
        }
        String set = options.environment.get("MCLE_BIN");
        if (set != null && !set.isEmpty()) {
            return set;
        }
        for (String entry : options.environment.getOrDefault("PATH", "").split(File.pathSeparator)) {
            Path candidate = Path.of(entry.isEmpty() ? "." : entry, "mcle");
            if (Files.isRegularFile(candidate) && Files.isExecutable(candidate)) {
                return candidate.toAbsolutePath().toString();
            }
        }
        throw new McleException(
                "no mcle binary: set MCLE_BIN, put mcle on PATH, or set MCLE_ENDPOINT");
    }

    private static McleInstance run(Options options) {
        String binary = findBinary(options);
        // A bare name is looked up on PATH by the shell.
        if (binary.contains("/") && !Files.isExecutable(Path.of(binary))) {
            throw new McleException("cannot run mcle: " + binary + " is not an executable file");
        }
        Path dir = null;
        Process process = null;
        boolean started = false;
        try {
            dir = Files.createTempDirectory("mcle-test-");
            Path portFile = dir.resolve("ports.json");
            Path log = dir.resolve("mcle.log");
            // A private CA, so parallel instances do not race to create the shared one.
            String caDir = options.environment.getOrDefault("MCLE_CA_DIR", "");
            if (caDir.isEmpty()) {
                caDir = dir.resolve("ca").toString();
            }
            List<String> command = new ArrayList<>(List.of("/bin/sh", "-c", WATCHDOG, "mcle-watchdog",
                    log.toString(), dir.toString(), binary, "start", "--port", "0",
                    "--port-file", portFile.toString(), "--ca-dir", caDir));
            for (String wire : List.of("kafka", "amqp", "registry", "dns")) {
                command.add("--" + wire + "-port");
                command.add("0");
            }
            command.addAll(options.args);
            ProcessBuilder builder = new ProcessBuilder(command)
                    .redirectOutput(ProcessBuilder.Redirect.DISCARD)
                    .redirectError(ProcessBuilder.Redirect.DISCARD);
            builder.environment().clear();
            builder.environment().putAll(options.environment);
            process = builder.start();
            McleClient client =
                    await(options, process, portFile, log, Path.of(caDir, "ca.pem"));
            started = true;
            return new McleInstance(client, process, dir);
        } catch (IOException e) {
            throw new McleException("cannot run mcle: " + e.getMessage(), e);
        } finally {
            if (!started) {
                stop(process, dir);
            }
        }
    }

    private static McleClient await(Options options, Process process, Path portFile, Path log,
            Path caPath) throws IOException {
        long deadline = System.nanoTime() + Duration.ofSeconds(30).toNanos();
        while (true) {
            McleClient client = ready(options, portFile, caPath);
            if (client != null) {
                return client;
            }
            String why = null;
            if (!process.isAlive()) {
                why = "mcle exited with " + process.exitValue();
            } else if (System.nanoTime() > deadline) {
                why = "mcle was not ready after 30s";
            }
            if (why != null) {
                String tail = Files.exists(log)
                        ? new String(Files.readAllBytes(log), StandardCharsets.UTF_8) : "";
                throw new McleException(
                        why + "\n" + tail.substring(Math.max(0, tail.length() - 2000)));
            }
            try {
                Thread.sleep(20);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
                throw new McleException("interrupted while starting mcle", e);
            }
        }
    }

    private static McleClient ready(Options options, Path portFile, Path caPath) {
        try {
            Map<String, Object> ports = McleClient.asMap(
                    Json.parse(Files.readString(portFile)));
            Map<String, String> wire = new LinkedHashMap<>();
            address(wire, ports, "kafka", "MCLE_KAFKA_BOOTSTRAP", "");
            address(wire, ports, "amqp", "MCLE_AMQP_ENDPOINT", "amqp://");
            address(wire, ports, "registry", "MCLE_REGISTRY", "");
            address(wire, ports, "dns", "MCLE_DNS", "");
            McleClient client = new McleClient("http://127.0.0.1:" + ports.get("http"), true,
                    caPath, wire, options.warnings);
            client.call("GET", "ready", null, null, null);
            return client;
        } catch (IOException | McleException e) {
            return null;
        }
    }

    private static void address(Map<String, String> wire, Map<String, Object> ports, String key,
            String variable, String scheme) {
        if (ports.get(key) != null) {
            wire.put(variable, scheme + "127.0.0.1:" + ports.get(key));
        }
    }

    /** A client of the whole instance, or of a shared one's default sandbox. */
    public McleClient client() {
        return client;
    }

    /** A new isolated sandbox; close it when done. */
    public McleSandbox sandbox() {
        return client.sandbox();
    }

    /** Stops a server this instance started. A shared one keeps running. */
    @Override
    public synchronized void close() {
        if (!closed) {
            closed = true;
            try {
                client.close();
            } finally {
                stop(process, dir);
            }
        }
    }

    private static void stop(Process process, Path dir) {
        if (process != null) {
            try {
                process.getOutputStream().close();
                if (!process.waitFor(15, TimeUnit.SECONDS)) {
                    process.destroy();
                }
            } catch (IOException e) {
                process.destroy();
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
        }
        if (dir != null && Files.exists(dir)) {
            try (Stream<Path> files = Files.walk(dir)) {
                files.sorted(Comparator.reverseOrder()).forEach(f -> f.toFile().delete());
            } catch (IOException | java.io.UncheckedIOException e) {
                // The watchdog removes the same directory; either may get there first.
            }
        }
    }
}
