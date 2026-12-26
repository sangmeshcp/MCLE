package io.github.sangmeshcp.mcle.testing;

import org.junit.jupiter.api.extension.ExtensionContext;
import org.junit.jupiter.api.extension.ExtensionContext.Namespace;
import org.junit.jupiter.api.extension.ExtensionContext.Store;
import org.junit.jupiter.api.extension.ParameterContext;
import org.junit.jupiter.api.extension.ParameterResolver;

/**
 * Gives tests an MCLE instance through parameters:
 *
 * <ul>
 *   <li>{@link McleSandbox}: a new sandbox for this test, deleted after it. On an instance the
 *       extension started, the default sandbox (where clients of clouds other than AWS land)
 *       is reset first; see {@link Builder#keepDefaultState()}.
 *   <li>{@link McleInstance} or {@link McleClient}: the instance itself.
 * </ul>
 *
 * <p>Use {@code @ExtendWith(McleExtension.class)}, or {@code @RegisterExtension} with
 * {@link #builder()} to set options. There is one instance per JVM and set of options, started
 * on first use and stopped when the test run ends.
 */
public final class McleExtension implements ParameterResolver {
    private static final Namespace NAMESPACE = Namespace.create(McleExtension.class);

    private final McleInstance.Options options;
    private final boolean keepDefaultState;

    public McleExtension() {
        this(new McleInstance.Options(), false);
    }

    private McleExtension(McleInstance.Options options, boolean keepDefaultState) {
        this.options = options;
        this.keepDefaultState = keepDefaultState;
    }

    public static Builder builder() {
        return new Builder();
    }

    public static final class Builder {
        private final McleInstance.Options options = new McleInstance.Options();
        private boolean keepDefaultState;

        public Builder binary(String path) {
            options.binary(path);
            return this;
        }

        public Builder endpoint(String url) {
            options.endpoint(url);
            return this;
        }

        public Builder args(String... flags) {
            options.args(flags);
            return this;
        }

        public Builder onWarning(java.util.function.Consumer<String> sink) {
            options.onWarning(sink);
            return this;
        }

        /**
         * Do not reset the default sandbox before each sandbox, so that what a
         * {@code @BeforeAll} created there stays. Needed too when tests run in parallel.
         */
        public Builder keepDefaultState() {
            keepDefaultState = true;
            return this;
        }

        public McleExtension build() {
            return new McleExtension(options, keepDefaultState);
        }
    }

    /* CloseableResource is what releases before JUnit 5.13 close. */
    @SuppressWarnings("deprecation")
    private static final class Closer implements Store.CloseableResource, AutoCloseable {
        private final AutoCloseable resource;

        Closer(AutoCloseable resource) {
            this.resource = resource;
        }

        @Override
        public void close() throws Exception {
            resource.close();
        }
    }

    private McleInstance instance(ExtensionContext context) {
        Store root = context.getRoot().getStore(NAMESPACE);
        Closer closer = root.getOrComputeIfAbsent(options.key(),
                key -> new Closer(McleInstance.start(options)), Closer.class);
        return (McleInstance) closer.resource;
    }

    @Override
    public boolean supportsParameter(ParameterContext parameter, ExtensionContext context) {
        Class<?> type = parameter.getParameter().getType();
        return type == McleSandbox.class || type == McleClient.class || type == McleInstance.class;
    }

    @Override
    public Object resolveParameter(ParameterContext parameter, ExtensionContext context) {
        McleInstance instance = instance(context);
        Class<?> type = parameter.getParameter().getType();
        if (type == McleInstance.class) {
            return instance;
        }
        if (type == McleClient.class) {
            return instance.client();
        }
        // One sandbox per test, shared by its @BeforeEach and test methods.
        Closer closer = context.getStore(NAMESPACE).getOrComputeIfAbsent(
                context.getUniqueId(), key -> {
                    if (instance.client().owned && !keepDefaultState) {
                        instance.client().resetDefaultSandbox();
                    }
                    return new Closer(instance.sandbox());
                }, Closer.class);
        return closer.resource;
    }
}
