package io.github.sangmeshcp.mcle.testing;

import com.google.api.gax.core.NoCredentialsProvider;
import com.google.api.gax.rpc.FixedHeaderProvider;
import com.google.cloud.secretmanager.v1.Replication;
import com.google.cloud.secretmanager.v1.Secret;
import com.google.cloud.secretmanager.v1.SecretManagerServiceClient;
import com.google.cloud.secretmanager.v1.SecretManagerServiceSettings;
import java.io.IOException;
import java.util.ArrayList;
import java.util.List;

/** The Google Cloud Secret Manager SDK over REST, which routes to a sandbox by header. */
final class Secrets {
    private static SecretManagerServiceClient client(McleClient mcle) throws IOException {
        return SecretManagerServiceClient.create(SecretManagerServiceSettings.newHttpJsonBuilder()
                .setEndpoint(mcle.url())
                .setCredentialsProvider(NoCredentialsProvider.create())
                .setHeaderProvider(FixedHeaderProvider.create(mcle.headers()))
                .build());
    }

    static void create(McleClient mcle, String id) {
        try (SecretManagerServiceClient secrets = client(mcle)) {
            secrets.createSecret("projects/mcle-project", id, Secret.newBuilder()
                    .setReplication(Replication.newBuilder()
                            .setAutomatic(Replication.Automatic.getDefaultInstance()))
                    .build());
        } catch (IOException e) {
            throw new AssertionError(e);
        }
    }

    static List<String> list(McleClient mcle) {
        List<String> names = new ArrayList<>();
        try (SecretManagerServiceClient secrets = client(mcle)) {
            secrets.listSecrets("projects/mcle-project").iterateAll().forEach(
                    s -> names.add(s.getName().substring(s.getName().lastIndexOf('/') + 1)));
        } catch (IOException e) {
            throw new AssertionError(e);
        }
        return names;
    }
}
