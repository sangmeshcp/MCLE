package io.github.sangmeshcp.mcle.gradle;

import org.gradle.api.Plugin;
import org.gradle.api.Project;
import org.gradle.api.provider.Provider;
import org.gradle.api.tasks.testing.Test;

/** Runs a build's tests against a private MCLE. */
public class McleGradlePlugin implements Plugin<Project> {
    @Override
    public void apply(Project project) {
        McleSettings settings = project.getExtensions().create("mcle", McleSettings.class);
        settings.getTests().convention(true);
        // One instance per project, so that projects may set different flags.
        Provider<McleService> service = project.getGradle().getSharedServices().registerIfAbsent(
                "mcle" + project.getPath(), McleService.class, spec -> {
                    spec.getParameters().getBinary().set(settings.getBinary());
                    spec.getParameters().getArgs().set(settings.getArgs());
                });
        settings.service(service);
        project.getTasks().withType(Test.class).configureEach(task -> {
            task.usesService(service);
            task.doFirst("mcle", ignored -> {
                if (settings.getTests().get()) {
                    task.environment(service.get().environment());
                }
            });
        });
    }
}
