package io.github.sangmeshcp.mcle.testing;

import com.google.api.gax.rpc.FixedHeaderProvider;
import com.google.cloud.NoCredentials;
import com.google.cloud.storage.BlobInfo;
import com.google.cloud.storage.BucketInfo;
import com.google.cloud.storage.Storage;
import com.google.cloud.storage.StorageOptions;
import java.nio.charset.StandardCharsets;
import java.util.Map;

/** The Cloud Storage SDK, which compresses its requests and sends updates as {@code POST}. */
final class Buckets {
    /** Writes, updates and reads an object; returns its content. */
    static String roundTrip(McleClient mcle, String bucket) {
        try (Storage storage = StorageOptions.newBuilder()
                .setHost(mcle.url())
                .setProjectId("mcle-project")
                .setCredentials(NoCredentials.getInstance())
                .setHeaderProvider(FixedHeaderProvider.create(mcle.headers()))
                .build().getService()) {
            storage.create(BucketInfo.of(bucket));
            BlobInfo object = BlobInfo.newBuilder(bucket, "greeting").build();
            storage.create(object, "hello".getBytes(StandardCharsets.UTF_8));
            storage.update(object.toBuilder().setMetadata(Map.of("k", "v")).build());
            String value = storage.get(object.getBlobId()).getMetadata().get("k");
            return new String(storage.readAllBytes(object.getBlobId()), StandardCharsets.UTF_8)
                    + " " + value;
        } catch (Exception e) {
            throw new AssertionError(e);
        }
    }
}
