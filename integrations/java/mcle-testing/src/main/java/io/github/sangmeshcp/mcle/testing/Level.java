package io.github.sangmeshcp.mcle.testing;

/** The fidelity {@link McleClient#assertNoGaps} requires. */
public enum Level {
    /** Every operation and option exists. */
    L1,
    /** Data operations also behave, not only store what they are given. */
    L2
}
