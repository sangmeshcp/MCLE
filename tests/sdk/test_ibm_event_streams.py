"""Event Streams: an instance's service credentials lead a Kafka client to MCLE's broker."""
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_platform_services import ResourceControllerV2
from kafka import KafkaAdminClient, KafkaConsumer, KafkaProducer
from kafka.admin import NewPartitions, NewTopic


def test_service_credentials_reach_the_kafka_broker(mcle_https):
    url, ca = mcle_https
    rc = ResourceControllerV2(authenticator=IAMAuthenticator("any-api-key", url=url, disable_ssl_verification=True))
    rc.set_service_url(url)
    rc.set_http_config({"verify": ca})
    inst = rc.create_resource_instance(name="events", target="us-south", resource_group="rg-es",
                                       resource_plan_id="messagehub-standard").get_result()
    creds = rc.create_resource_key(name="events-key", source=inst["id"]).get_result()["credentials"]
    brokers = creds["kafka_brokers_sasl"]
    assert creds["user"] == "token" and creds["password"] == creds["apikey"]
    assert rc.get_resource_instance(inst["id"]).get_result()["extensions"]["kafka_brokers_sasl"] == brokers

    login = dict(bootstrap_servers=brokers, security_protocol="SASL_SSL", sasl_mechanism="PLAIN",
                 sasl_plain_username=creds["user"], sasl_plain_password=creds["password"], ssl_cafile=ca)
    admin = KafkaAdminClient(**login)
    admin.create_topics([NewTopic("es-orders", num_partitions=1, replication_factor=3,
                                  topic_configs={"retention.ms": "3600000"})])
    admin.create_partitions({"es-orders": NewPartitions(total_count=2)})
    producer = KafkaProducer(**login)
    producer.send("es-orders", value=b"placed", partition=1).get(timeout=10)
    producer.close()
    consumer = KafkaConsumer("es-orders", auto_offset_reset="earliest", consumer_timeout_ms=5000, **login)
    assert next(consumer).value == b"placed"
    consumer.close()
    admin.delete_topics(["es-orders"])
    assert "es-orders" not in admin.list_topics()
    admin.close()
