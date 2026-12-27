# verifies(L2): oci/ons: CreateSubscription, PublishMessage
"""A notification published to a topic with a function subscription runs the function."""
import base64
import time

import oci

from test_oci_functions import COMP, M, _oci_clients


def test_function_subscription(mcle, tmp_path):
    functions, _ = _oci_clients(mcle, tmp_path)
    signer = dict(service_endpoint=mcle)
    config = {"region": "us-ashburn-1", "tenancy": "ocid1.tenancy.oc1..t", "user": "ocid1.user.oc1..u",
              "fingerprint": "aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99",
              "key_file": str(tmp_path / "key.pem")}
    control = oci.ons.NotificationControlPlaneClient(config, **signer)
    data = oci.ons.NotificationDataPlaneClient(config, **signer)

    out = tmp_path / "seen"
    source = f"def handler(event, context):\n    open({str(out)!r}, 'w').write(event['hello'])\n    return {{}}\n"
    app = functions.create_application(M.CreateApplicationDetails(
        compartment_id=COMP, display_name="ons-app", subnet_ids=[])).data
    image = "data:text/x-python;base64," + base64.b64encode(source.encode()).decode()
    # Newer SDKs replaced the `image` argument with typed source details.
    if hasattr(M, "CreateContainerImageFunctionSourceDetails"):
        code = {"source_details": M.CreateContainerImageFunctionSourceDetails(image=image)}
    else:
        code = {"image": image}
    function = functions.create_function(M.CreateFunctionDetails(
        application_id=app.id, display_name="on-note", memory_in_mbs=128, **code)).data
    topic = control.create_topic(oci.ons.models.CreateTopicDetails(name="ons-fn", compartment_id=COMP)).data
    data.create_subscription(oci.ons.models.CreateSubscriptionDetails(
        topic_id=topic.topic_id, compartment_id=COMP, protocol="ORACLE_FUNCTIONS", endpoint=function.id))

    data.publish_message(topic.topic_id, oci.ons.models.MessageDetails(body='{"hello": "world"}'))
    deadline = time.time() + 30
    while not out.exists() or not out.read_text():
        assert time.time() < deadline, "the function did not run"
        time.sleep(0.2)
    assert out.read_text() == "world"
