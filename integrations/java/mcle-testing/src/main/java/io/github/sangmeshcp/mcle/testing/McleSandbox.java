package io.github.sangmeshcp.mcle.testing;

import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.stream.Collectors;

/**
 * One sandbox of an instance, deleted when closed.
 *
 * <p>AWS clients using {@link #accessKey()} land in it. Other clouds' clients must send
 * {@link #headers()}; on an instance this run owns, their calls in the default sandbox made
 * after this sandbox was created are read and judged as well, which includes the calls of
 * tests running at the same time.
 */
public final class McleSandbox extends McleClient {
    private final String id;
    private final String accessKey;
    private final Map<String, String> sandboxEnv;
    private final Set<String> defaultBefore;
    private boolean closed;

    McleSandbox(McleClient parent, Map<String, Object> made) {
        super(parent.url, parent.owned, parent.caPath, parent.wire, parent.warnings);
        id = (String) made.get("id");
        accessKey = (String) made.get("access_key");
        sandboxEnv = strings(made.get("env"));
        scopes.clear();
        scopes.add(id);
        defaultBefore = entries(DEFAULT_SANDBOX).stream()
                .map(e -> String.valueOf(e.get("request_id")))
                .collect(Collectors.toSet());
        if (owned) {
            scopes.add(DEFAULT_SANDBOX);
            baseline.addAll(defaultBefore);
        }
    }

    public String id() {
        return id;
    }

    @Override
    public String accessKey() {
        return accessKey;
    }

    @Override
    public Map<String, String> headers() {
        return Map.of(SANDBOX_HEADER, id);
    }

    @Override
    public Map<String, String> env() {
        Map<String, String> env = new java.util.TreeMap<>(sandboxEnv);
        env.putAll(wire);
        return env;
    }

    @Override
    public void assertNoGaps(Level level, boolean allowNoCalls) {
        if (!owned) {
            List<Gap> stray = group(entries(DEFAULT_SANDBOX).stream()
                    .filter(e -> !defaultBefore.contains(String.valueOf(e.get("request_id"))))
                    .collect(Collectors.toList()), level);
            if (!stray.isEmpty()) {
                warnings.accept("gaps in the shared default sandbox, which may or may not be this "
                        + "test's: " + stray);
            }
        }
        super.assertNoGaps(level, allowNoCalls);
    }

    /** Sandboxes do not nest. */
    @Override
    public McleSandbox sandbox() {
        throw new McleException("sandboxes do not nest; call sandbox() on the instance client");
    }

    @Override
    public void close() {
        if (!closed) {
            closed = true;
            restoreFaults();
            call("DELETE", "sandboxes/" + id, null, null, null);
        }
    }
}
