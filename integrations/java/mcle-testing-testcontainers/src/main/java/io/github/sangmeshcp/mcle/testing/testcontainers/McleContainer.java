package io.github.sangmeshcp.mcle.testing.testcontainers;

import com.github.dockerjava.api.model.ExposedPort;
import com.github.dockerjava.api.model.PortBinding;
import com.github.dockerjava.api.model.Ports;
import io.github.sangmeshcp.mcle.testing.McleClient;
import java.io.IOException;
import java.net.ServerSocket;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import org.testcontainers.containers.GenericContainer;
import org.testcontainers.containers.wait.strategy.Wait;
import org.testcontainers.utility.DockerImageName;

/**
 * MCLE in a container, with its HTTP port on the same number inside and outside so that URLs it
 * generates work from the host. Wire protocol ports are not published.
 */
public class McleContainer extends GenericContainer<McleContainer> {
    private final int port;

    /**
     * @param image an image built from this repository
     * @param args extra {@code mcle start} flags
     */
    public McleContainer(String image, String... args) {
        super(DockerImageName.parse(image));
        port = freePort();
        List<String> command = new ArrayList<>(List.of("start", "--port", Integer.toString(port)));
        command.addAll(List.of(args));
        withCommand(command.toArray(new String[0]));
        withEnv("MCLE_ENDPOINT", "http://localhost:" + port);
        withExposedPorts(port);
        withCreateContainerCmdModifier(cmd -> cmd.getHostConfig().withPortBindings(
                new PortBinding(Ports.Binding.bindPort(port), new ExposedPort(port))));
        waitingFor(Wait.forHttp("/_mcle/ready").forPort(port)
                .withStartupTimeout(Duration.ofMinutes(1)));
    }

    private static int freePort() {
        try (ServerSocket socket = new ServerSocket(0)) {
            return socket.getLocalPort();
        } catch (IOException e) {
            throw new IllegalStateException("no free port", e);
        }
    }

    public String url() {
        return "http://" + getHost() + ":" + port;
    }

    /** A client of the whole container; call after {@link #start()}. */
    public McleClient client() {
        return McleClient.connect(url(), true);
    }
}
