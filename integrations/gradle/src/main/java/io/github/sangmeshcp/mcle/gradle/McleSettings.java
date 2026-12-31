package io.github.sangmeshcp.mcle.gradle;

import javax.inject.Inject;
import org.gradle.api.Task;
import org.gradle.api.provider.ListProperty;
import org.gradle.api.provider.Property;
import org.gradle.api.provider.Provider;
import org.gradle.process.ProcessForkOptions;

/** The {@code mcle { ... }} block. */
public abstract class McleSettings {
    private Provider<McleService> service;

    /** The mcle binary, overriding {@code MCLE_BIN} and {@code PATH}. */
    public abstract Property<String> getBinary();

    /** Extra {@code mcle start} flags, such as {@code "--iam", "enforce"}. */
    public abstract ListProperty<String> getArgs();

    /** Whether {@code Test} tasks run against MCLE; {@code true} by default. */
    public abstract Property<Boolean> getTests();

    @Inject
    public McleSettings() {}

    void service(Provider<McleService> provider) {
        service = provider;
    }

    /** Gives a task that starts a process, such as {@code Exec}, the MCLE client settings. */
    public <T extends Task & ProcessForkOptions> void use(T task) {
        Provider<McleService> used = service;
        task.usesService(used);
        task.doFirst("mcle", ignored -> task.environment(used.get().environment()));
    }
}
