package io.github.sangmeshcp.mcle.testing;

/** An operation the emulator did not emulate. */
public final class Gap {
    private final String cloud;
    private final String service;
    private final String op;
    private final String level;
    private final int status;
    private final int calls;

    Gap(String cloud, String service, String op, String level, int status, int calls) {
        this.cloud = cloud;
        this.service = service;
        this.op = op;
        this.level = level;
        this.status = status;
        this.calls = calls;
    }

    public String cloud() {
        return cloud;
    }

    public String service() {
        return service;
    }

    public String op() {
        return op;
    }

    /** {@code L0} for not implemented, {@code L1} for stored only. */
    public String level() {
        return level;
    }

    public int status() {
        return status;
    }

    public int calls() {
        return calls;
    }

    @Override
    public String toString() {
        String why = level.equals("L0") ? "not implemented" : "stored only (L1)";
        return cloud + "/" + service + "/" + op + ": " + why + ", " + calls + " call(s)";
    }
}
