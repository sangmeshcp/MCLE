package io.github.sangmeshcp.mcle.testing;

import java.util.LinkedHashMap;
import java.util.Map;

/** Narrows messages, invocations and requests. Immutable: each method returns a new filter. */
public final class Filter {
    private static final Filter ALL = new Filter(new LinkedHashMap<>());

    private final Map<String, String> query;

    private Filter(Map<String, String> query) {
        this.query = query;
    }

    public static Filter all() {
        return ALL;
    }

    /**
     * Any query parameter of the endpoint, such as {@code outcome} or {@code request_id} of
     * {@code GET /_mcle/requests}.
     */
    public Filter where(String name, String value) {
        Map<String, String> next = new LinkedHashMap<>(query);
        next.put(name, value);
        return new Filter(next);
    }

    public Filter cloud(String cloud) {
        return where("cloud", cloud);
    }

    public Filter service(String service) {
        return where("service", service);
    }

    /** The queue, stream or function (messages and invocations). */
    public Filter name(String name) {
        return where("name", name);
    }

    /** The operation (requests). */
    public Filter op(String op) {
        return where("op", op);
    }

    public Filter limit(int limit) {
        return where("limit", Integer.toString(limit));
    }

    Map<String, String> query() {
        return query;
    }
}
