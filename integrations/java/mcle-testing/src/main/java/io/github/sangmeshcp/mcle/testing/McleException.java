package io.github.sangmeshcp.mcle.testing;

/** The emulator could not be started or reached, or refused a management call. */
public class McleException extends RuntimeException {
    private static final long serialVersionUID = 1L;

    public McleException(String message) {
        super(message);
    }

    public McleException(String message, Throwable cause) {
        super(message, cause);
    }
}
