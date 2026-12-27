"""OCI Notifications: one topic, with no subscription.

verifies(L3): oci/ons: CreateTopic, GetTopic!NotAuthorizedOrNotFound, UpdateTopic, DeleteTopic
"""

import os
import time

import oci

from common import PREFIX, Cleanup, expect_failure, required

# A new topic is CREATING for a moment.
SETTLE = float(os.environ.get("PARITY_SETTLE_SECONDS", "15"))


def main():
    compartment = required("OCI_COMPARTMENT_ID", "the OCID of a test compartment")
    config = oci.config.from_file(os.environ.get("OCI_CONFIG_FILE") or oci.config.DEFAULT_LOCATION,
                                  os.environ.get("OCI_CLI_PROFILE") or "DEFAULT")
    client = oci.ons.NotificationControlPlaneClient(config)
    name = f"{PREFIX}-topic"
    with Cleanup() as cleanup:
        topic = client.create_topic(oci.ons.models.CreateTopicDetails(
            name=name, compartment_id=compartment, description="parity")).data
        cleanup.add(f"topic {name} {topic.topic_id}", client.delete_topic, topic_id=topic.topic_id)
        time.sleep(SETTLE)
        client.get_topic(topic.topic_id)
        client.update_topic(topic.topic_id, oci.ons.models.TopicAttributesDetails(description="changed"))
        # An OCID of the right shape that nothing has.
        missing = topic.topic_id[:topic.topic_id.rfind(".") + 1] + "a" * 60
        expect_failure("NotAuthorizedOrNotFound", lambda e: getattr(e, "code", None),
                       client.get_topic, missing)
        client.delete_topic(topic.topic_id)
        cleanup.done(f"topic {name} {topic.topic_id}")


if __name__ == "__main__":
    main()
