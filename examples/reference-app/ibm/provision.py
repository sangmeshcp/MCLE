"""The resources of `main.tf`, made with the SDKs, for machines that cannot download the IBM
Terraform provider. CI applies `main.tf`; keep the two alike.
"""

import base64
import json
import os
import secrets
from pathlib import Path

import ibm_boto3
from ibm_botocore.client import Config
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_code_engine_sdk.code_engine_v2 import CodeEngineV2
from ibm_eventnotifications.event_notifications_v1 import EventNotificationsV1
from ibm_platform_services import IamIdentityV1, IamPolicyManagementV1, ResourceControllerV2
from ibm_secrets_manager_sdk.secrets_manager_v2 import SecretsManagerV2
from ibmcloudant.cloudant_v1 import CloudantV1

region = "us-south"
authenticator = IAMAuthenticator(os.environ["IBMCLOUD_API_KEY"])
claims = authenticator.token_manager.get_token().split(".")[1]
account = json.loads(base64.urlsafe_b64decode(claims + "=" * (-len(claims) % 4)))["account"]["bss"]

controller = ResourceControllerV2(authenticator=authenticator)
instances = {}
for name, service, plan, location in [
    ("cos", "cloud-object-storage", "standard", "global"),
    ("secrets", "secrets-manager", "standard", region),
    ("events", "event-notifications", "standard", region),
    ("cloudant", "cloudantnosqldb", "standard", region),
    ("postgresql", "databases-for-postgresql", "standard", region),
    ("logs", "logs", "standard", region),
    ("monitoring", "sysdig-monitor", "graduated-tier", region),
]:
    instances[name] = controller.create_resource_instance(
        name=f"refapp-{name}", resource_group="default", target=location,
        resource_plan_id=f"{service}-{plan}",
    ).get_result()
guid = {name: found["guid"] for name, found in instances.items()}

objects = ibm_boto3.client(
    "s3",
    ibm_api_key_id=os.environ["IBMCLOUD_API_KEY"],
    ibm_service_instance_id=instances["cos"]["crn"],
    ibm_auth_endpoint="https://iam.cloud.ibm.com/identity/token",
    config=Config(signature_version="oauth"),
    endpoint_url=f"https://s3.{region}.cloud-object-storage.appdomain.cloud",
)
buckets = {name: f"refapp-{name}" for name in ["orders", "config"]}
for bucket in buckets.values():
    objects.create_bucket(Bucket=bucket, CreateBucketConfiguration={"LocationConstraint": f"{region}-standard"})
objects.put_object(Bucket=buckets["config"], Key="config.json", Body=json.dumps({"currency": "EUR"}))

engine = CodeEngineV2(authenticator=authenticator)
engine.set_service_url(f"https://api.{region}.codeengine.cloud.ibm.com/v2")
project = engine.create_project(name="refapp").get_result()["id"]
source = (Path(__file__).parent / "function" / "func.py").read_bytes()
bootstrap = os.environ["TF_VAR_kafka_bootstrap"]
function = engine.create_function(
    project_id=project, name="refapp-consume", runtime="python-3.11",
    code_reference="data:text/plain;base64," + base64.b64encode(source).decode(),
    run_env_variables=[
        {"type": "literal", "name": "KAFKA_BOOTSTRAP", "value": bootstrap},
        {"type": "literal", "name": "TOPIC", "value": "orders"},
    ],
).get_result()

events = EventNotificationsV1(authenticator=authenticator)
events.set_service_url(f"https://{region}.event-notifications.cloud.ibm.com/event-notifications")
event_source = events.create_sources(
    guid["events"], name="refapp-orders", description="Orders", enabled=True
).get_result()["id"]
topic = events.create_topic(
    guid["events"], name="refapp-orders",
    sources=[{"id": event_source, "rules": [{"enabled": True, "event_type_filter": "$.*"}]}],
).get_result()["id"]
destination = events.create_destination(
    guid["events"], name="refapp-consume", type="webhook",
    config={"params": {"url": function["endpoint"], "verb": "post"}},
).get_result()["id"]
events.create_subscription(guid["events"], name="refapp-consume", topic_id=topic, destination_id=destination)

cloudant_url = "https://" + instances["cloudant"]["extensions"]["endpoints"]["public"]
documents = CloudantV1(authenticator=authenticator)
documents.set_service_url(cloudant_url)
documents.put_database(db="orders")

login = controller.create_resource_key(name="refapp-worker", source=instances["postgresql"]["crn"]).get_result()

vault = SecretsManagerV2(authenticator=authenticator)
vault.set_service_url(f"https://{guid['secrets']}.{region}.secrets-manager.appdomain.cloud")
stored = {}
for name, payload in [("api-token", secrets.token_urlsafe(24)), ("db", json.dumps(login["credentials"]))]:
    stored[name] = vault.create_secret(
        secret_prototype={"secret_type": "arbitrary", "name": f"refapp-{name}", "payload": payload}
    ).get_result()["id"]

identity = IamIdentityV1(authenticator=authenticator)
ids = {}
for who in ["service", "worker"]:
    service_id = identity.create_service_id(account_id=account, name=f"refapp-{who}").get_result()
    key = identity.create_api_key(name=f"refapp-{who}", iam_id=service_id["iam_id"]).get_result()
    ids[who] = (service_id["iam_id"], key["apikey"])

cos = ("cloud-object-storage", guid["cos"], "bucket")
vaulted = ("secrets-manager", guid["secrets"], "secret")
policies = IamPolicyManagementV1(authenticator=authenticator)
for who, role, (service, instance, kind), resource in [
    ("service", "Reader", cos, buckets["config"]),
    ("service", "Writer", cos, buckets["orders"]),
    ("service", "Reader", vaulted, stored["api-token"]),
    ("service", "Writer", ("event-notifications", guid["events"], None), None),
    ("service", "Writer", ("logs", None, None), None),
    ("service", "Writer", ("sysdig-monitor", None, None), None),
    ("worker", "Reader", cos, buckets["config"]),
    ("worker", "Reader", cos, buckets["orders"]),
    ("worker", "Reader", vaulted, stored["db"]),
    ("worker", "Writer", ("cloudantnosqldb", None, None), None),
    ("worker", "Writer", ("logs", None, None), None),
    ("worker", "Writer", ("sysdig-monitor", None, None), None),
]:
    named = {
        "accountId": account, "serviceName": service, "serviceInstance": instance,
        "resourceType": kind, "resource": resource,
    }
    policies.create_policy(
        type="access",
        subjects=[{"attributes": [{"name": "iam_id", "value": ids[who][0]}]}],
        roles=[{"role_id": f"crn:v1:bluemix:public:iam::::serviceRole:{role}"}],
        resources=[{"attributes": [{"name": n, "value": v} for n, v in named.items() if v]}],
    )

env = {
    "REGION": region,
    "COS_INSTANCE": instances["cos"]["crn"],
    "CONFIG_BUCKET": buckets["config"],
    "ORDERS_BUCKET": buckets["orders"],
    "SECRETS_GUID": guid["secrets"],
    "LOGS_GUID": guid["logs"],
}
outputs = {
    "service": {
        "apikey": ids["service"][1],
        "env": {**env, "TOKEN_SECRET": stored["api-token"], "EVENTS_GUID": guid["events"], "EVENT_SOURCE": event_source},
    },
    "worker": {
        "apikey": ids["worker"][1],
        "env": {**env, "DB_SECRET": stored["db"], "CLOUDANT_URL": cloudant_url, "TABLE": "orders",
                "TOPIC": "orders", "KAFKA_BOOTSTRAP": bootstrap},
    },
    "check": {
        "env": env, "token_secret": stored["api-token"], "db_secret": stored["db"],
        "cloudant_url": cloudant_url, "table": "orders",
    },
}
Path("outputs.json").write_text(json.dumps({name: {"value": value} for name, value in outputs.items()}))
