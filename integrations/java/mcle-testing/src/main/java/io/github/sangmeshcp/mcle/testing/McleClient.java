package io.github.sangmeshcp.mcle.testing;

import java.io.IOException;
import java.net.URI;
import java.net.URLEncoder;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.nio.charset.StandardCharsets;
import java.nio.file.Path;
import java.time.Duration;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Comparator;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.StringJoiner;
import java.util.TreeMap;
import java.util.function.Consumer;
import java.util.stream.Collectors;

/**
 * Client for the management API ({@code /_mcle}) of one MCLE instance.
 *
 * <p>An <em>owned</em> instance is one this test run started, so every call it records comes
 * from this run. On a shared instance only the default sandbox (or, for a {@link McleSandbox},
 * that sandbox) is read and judged.
 *
 * <p>Fault rules and the clock belong to the whole instance, not to a sandbox.
 */
public class McleClient implements AutoCloseable {
    static final String DEFAULT_SANDBOX = "default";
    static final String SANDBOX_HEADER = "x-mcle-sandbox";

    /** Management calls never go through a proxy. */
    private static final HttpClient HTTP = HttpClient.newBuilder()
            .proxy(HttpClient.Builder.NO_PROXY)
            .version(HttpClient.Version.HTTP_1_1)
            .connectTimeout(Duration.ofSeconds(10))
            .build();

    final String url;
    final boolean owned;
    final Path caPath;
    final Map<String, String> wire;
    Consumer<String> warnings;

    /** Sandboxes read and judged; {@code null} is the whole instance. */
    final List<String> scopes = new ArrayList<>();
    final Set<String> baseline = new HashSet<>();
    private final Map<String, Map<String, Object>> seen = new LinkedHashMap<>();
    private Object faultsBefore;

    McleClient(String url, boolean owned, Path caPath, Map<String, String> wire,
            Consumer<String> warnings) {
        this.url = url.replaceAll("/+$", "");
        this.owned = owned;
        this.caPath = caPath;
        this.wire = wire;
        this.warnings = warnings;
        scopes.add(owned ? null : DEFAULT_SANDBOX);
    }

    /**
     * Uses a server that is already running. {@code owned} says that only this test run sends
     * it requests, which lets the assertions judge every call rather than one sandbox.
     */
    public static McleClient connect(String url, boolean owned) {
        McleClient client = new McleClient(url, owned, null, Map.of(),
                message -> System.err.println("mcle: warning: " + message));
        client.call("GET", "ready", null, null, null);
        return client;
    }

    public String url() {
        return url;
    }

    public boolean owned() {
        return owned;
    }

    /** The CA certificate of an instance this run started, for HTTPS clients; else null. */
    public Path caPath() {
        return caPath;
    }

    /** The AWS access key that routes to this client's sandbox. */
    public String accessKey() {
        return "test";
    }

    /** MCLE accepts any secret. */
    public String secretAccessKey() {
        return "test";
    }

    public String region() {
        return "us-east-1";
    }

    /** Headers that route a request of any cloud to this client's sandbox. */
    public Map<String, String> headers() {
        return Map.of();
    }

    /**
     * The variables of {@code mcle env}, with the addresses of the Kafka, AMQP, registry and
     * DNS listeners of an instance this run started. A JVM cannot change its own environment:
     * pass these to child processes, or read endpoints and keys from them.
     */
    public Map<String, String> env() {
        Map<String, String> env = new TreeMap<>(strings(call("GET", "env", null, null, null)));
        env.putAll(wire);
        return env;
    }

    static Map<String, String> strings(Object object) {
        Map<String, String> out = new LinkedHashMap<>();
        asMap(object).forEach((k, v) -> out.put(k, String.valueOf(v)));
        return out;
    }

    @SuppressWarnings("unchecked")
    static Map<String, Object> asMap(Object value) {
        return (Map<String, Object>) value;
    }

    @SuppressWarnings("unchecked")
    static List<Map<String, Object>> asRows(Object value) {
        return (List<Map<String, Object>>) value;
    }

    Object call(String method, String path, Map<String, String> query, Object body,
            String sandbox) {
        StringBuilder uri = new StringBuilder(url).append("/_mcle/").append(path);
        if (query != null && !query.isEmpty()) {
            StringJoiner joined = new StringJoiner("&", "?", "");
            query.forEach((k, v) -> joined.add(encode(k) + "=" + encode(v)));
            uri.append(joined);
        }
        String what = method + " /_mcle/" + path;
        HttpRequest.Builder request = HttpRequest.newBuilder()
                .timeout(Duration.ofSeconds(30))
                .header("content-type", "application/json");
        if (sandbox != null) {
            request.header(SANDBOX_HEADER, sandbox);
        }
        HttpResponse<String> response;
        try {
            request.uri(URI.create(uri.toString())).method(method, body == null
                    ? HttpRequest.BodyPublishers.noBody()
                    : HttpRequest.BodyPublishers.ofString(Json.write(body)));
            response = HTTP.send(request.build(),
                    HttpResponse.BodyHandlers.ofString(StandardCharsets.UTF_8));
        } catch (IOException | IllegalArgumentException e) {
            throw new McleException(what + ": " + e, e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new McleException(what + ": interrupted", e);
        }
        if (response.statusCode() >= 300) {
            throw new McleException(
                    what + ": HTTP " + response.statusCode() + ": " + response.body().trim());
        }
        return response.body().isEmpty() ? null : Json.parse(response.body());
    }

    private static String encode(String s) {
        return URLEncoder.encode(s, StandardCharsets.UTF_8);
    }

    private List<Map<String, Object>> rows(String path, Map<String, String> query) {
        List<Map<String, Object>> all = new ArrayList<>();
        for (String scope : scopes) {
            all.addAll(asRows(call("GET", path, query, null, scope)));
        }
        return all;
    }

    /** Queue and stream contents, read without consuming them. */
    public List<Map<String, Object>> messages() {
        return messages(Filter.all());
    }

    public List<Map<String, Object>> messages(Filter filter) {
        return rows("messages", filter.query());
    }

    /** Function calls with payload, result, error and logs. */
    public List<Map<String, Object>> invocations() {
        return invocations(Filter.all());
    }

    public List<Map<String, Object>> invocations(Filter filter) {
        return rows("invocations", filter.query());
    }

    /** Email and SMS the emulator captured and did not send, oldest first. */
    public List<Map<String, Object>> mailbox() {
        return rows("mailbox", null);
    }

    /** Recent API calls, oldest first. */
    public List<Map<String, Object>> requests() {
        return requests(Filter.all());
    }

    public List<Map<String, Object>> requests(Filter filter) {
        List<Map<String, Object>> all = rows("requests", filter.query());
        all.sort(Comparator.comparing(r -> String.valueOf(r.get("time"))));
        return all;
    }

    /** Deletes resources and recorded calls. Calls made so far are still judged. */
    public void reset() {
        collect();
        for (String scope : scopes) {
            call("POST", "reset", null, null, scope);
        }
        baseline.clear();
    }

    /**
     * Moves the emulator's clock forward, for the whole instance and for good. The instance
     * needs {@code --clock fixed:<RFC 3339 time>} or {@code MCLE_CLOCK}.
     */
    public void advanceClock(Duration by) {
        long before = advance(0);
        long after = advance(by.toMillis());
        // The real clock ignores the request without saying so. Times are whole seconds, so
        // very short advances cannot be checked.
        if (by.getSeconds() >= 2 && after - before < by.getSeconds() - 1) {
            throw new McleException("the clock did not move: start the instance with "
                    + "--clock fixed:<RFC 3339 time> (or MCLE_CLOCK)");
        }
    }

    private long advance(long millis) {
        Object out = call("POST", "clock/advance", null, Map.of("ms", millis), null);
        return ((Number) asMap(out).get("now")).longValue();
    }

    private void rememberFaults() {
        if (faultsBefore == null) {
            faultsBefore = call("GET", "faults", null, null, null);
        }
    }

    /**
     * Adds fault rules (maps as in {@code --faults}) and returns all rules. Rules apply to the
     * whole instance and are removed again when this client is closed.
     */
    @SafeVarargs
    public final List<Map<String, Object>> faults(Map<String, ?>... rules) {
        if (rules.length > 0) {
            rememberFaults();
            call("POST", "faults", null, Arrays.asList(rules), null);
        }
        return asRows(call("GET", "faults", null, null, null));
    }

    /** Removes all rules until this client is closed. */
    public void clearFaults() {
        rememberFaults();
        call("DELETE", "faults", null, null, null);
    }

    void restoreFaults() {
        if (faultsBefore != null) {
            call("PUT", "faults", null, faultsBefore, null);
            faultsBefore = null;
        }
    }

    List<Map<String, Object>> entries(String scope) {
        Object report = call("GET", "report", Map.of("format", "json"), null, scope);
        return asRows(asMap(report).get("entries"));
    }

    private void collect() {
        for (String scope : scopes) {
            for (Map<String, Object> e : entries(scope)) {
                String id = String.valueOf(e.get("request_id"));
                if (!baseline.contains(id)) {
                    seen.put(id, e);
                }
            }
        }
    }

    static boolean isGap(Map<String, ?> entry, Level level) {
        // MCLE records unknown services and refused options as L0.
        return "L0".equals(entry.get("level"))
                || (level == Level.L2 && "L1".equals(entry.get("level"))
                        && "Data".equals(entry.get("plane")));
    }

    static List<Gap> group(Iterable<Map<String, Object>> entries, Level level) {
        Map<List<Object>, Integer> counts = new LinkedHashMap<>();
        for (Map<String, Object> e : entries) {
            if (isGap(e, level)) {
                counts.merge(Arrays.asList(e.get("cloud"), e.get("service"), e.get("op"),
                        e.get("level"), e.get("status")), 1, Integer::sum);
            }
        }
        return counts.entrySet().stream()
                .map(c -> {
                    List<Object> k = c.getKey();
                    return new Gap((String) k.get(0), (String) k.get(1), (String) k.get(2),
                            (String) k.get(3), ((Number) k.get(4)).intValue(), c.getValue());
                })
                .sorted(Comparator.comparing(Gap::toString))
                .collect(Collectors.toList());
    }

    /** Judged calls that were not emulated at {@code level}. */
    public List<Gap> gaps(Level level) {
        collect();
        return group(seen.values(), level);
    }

    /**
     * Fails, naming the operations, if a judged call was not emulated at {@code level}. Fails
     * too when no call was recorded, which usually means the code under test is not talking to
     * this instance or sandbox.
     */
    public void assertNoGaps(Level level) {
        assertNoGaps(level, false);
    }

    public void assertNoGaps(Level level, boolean allowNoCalls) {
        List<Gap> found = gaps(level);
        if (!found.isEmpty()) {
            throw new AssertionError("MCLE did not emulate " + found.size() + " operation(s) at "
                    + level + ":\n"
                    + found.stream().map(g -> "  " + g).collect(Collectors.joining("\n")));
        }
        if (seen.isEmpty() && !allowNoCalls) {
            throw new AssertionError("MCLE recorded no calls here, so there is nothing to judge. "
                    + "Check that the code under test uses this instance (and, for a sandbox, its "
                    + "access key or the " + SANDBOX_HEADER
                    + " header), or pass allowNoCalls = true.");
        }
    }

    /** A new isolated sandbox; close it when done. */
    public McleSandbox sandbox() {
        return new McleSandbox(this,
                asMap(call("POST", "sandboxes", null, Map.of(), null)));
    }

    /** Deletes resources created in the default sandbox. */
    void resetDefaultSandbox() {
        call("POST", "reset", null, null, DEFAULT_SANDBOX);
    }

    /** Removes the fault rules this client added. Stopping an instance is separate. */
    @Override
    public void close() {
        restoreFaults();
    }
}
