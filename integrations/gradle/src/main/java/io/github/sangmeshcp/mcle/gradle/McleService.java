package io.github.sangmeshcp.mcle.gradle;

import io.github.sangmeshcp.mcle.testing.McleInstance;
import java.util.Map;
import org.gradle.api.provider.ListProperty;
import org.gradle.api.provider.Property;
import org.gradle.api.services.BuildService;
import org.gradle.api.services.BuildServiceParameters;

/** One MCLE for the build: started by the first task that needs it, stopped when it ends. */
public abstract class McleService implements BuildService<McleService.Parameters>, AutoCloseable {
    public interface Parameters extends BuildServiceParameters {
        Property<String> getBinary();

        ListProperty<String> getArgs();
    }

    private McleInstance instance;

    synchronized Map<String, String> environment() {
        if (instance == null) {
            McleInstance.Options options = new McleInstance.Options()
                    .args(getParameters().getArgs().get().toArray(new String[0]));
            if (getParameters().getBinary().isPresent()) {
                options.binary(getParameters().getBinary().get());
            }
            instance = McleInstance.start(options);
        }
        return instance.client().env();
    }

    @Override
    public synchronized void close() {
        if (instance != null) {
            instance.close();
            instance = null;
        }
    }
}
