# verifies(L2): oci/ons: PublishMessage
import json
import threading
import time
from http.server import BaseHTTPRequestHandler, HTTPServer

import oci
import pytest
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa

FINGERPRINT = "aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99"
COMP = "ocid1.compartment.oc1..c"


@pytest.fixture
def clients(mcle, tmp_path):
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    key_file = tmp_path / "key.pem"
    key_file.write_bytes(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.TraditionalOpenSSL,
                                           serialization.NoEncryption()))
    cfg = {"region": "us-ashburn-1", "tenancy": "ocid1.tenancy.oc1..t", "user": "ocid1.user.oc1..u",
           "fingerprint": FINGERPRINT, "key_file": str(key_file)}
    signer = oci.signer.Signer(cfg["tenancy"], cfg["user"], FINGERPRINT, str(key_file))
    kw = {"signer": signer, "service_endpoint": mcle}
    return oci.ons.NotificationControlPlaneClient(cfg, **kw), oci.ons.NotificationDataPlaneClient(cfg, **kw)


def test_publish_to_https_subscriptions(clients):
    cp, dp = clients
    m = oci.ons.models
    seen = []

    class Hook(BaseHTTPRequestHandler):
        def do_POST(self):
            seen.append((self.headers, self.rfile.read(int(self.headers["Content-Length"]))))
            self.send_response(200)
            self.end_headers()

        def log_message(self, *a):
            pass

    srv = HTTPServer(("127.0.0.1", 0), Hook)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    topic = cp.create_topic(m.CreateTopicDetails(name="alerts", compartment_id=COMP)).data.topic_id
    other = cp.create_topic(m.CreateTopicDetails(name="other", compartment_id=COMP)).data.topic_id
    for t in (topic, other):
        dp.create_subscription(m.CreateSubscriptionDetails(
            topic_id=t, compartment_id=COMP, protocol="CUSTOM_HTTPS", endpoint=f"http://127.0.0.1:{srv.server_port}/{t[-6:]}"))
    dp.create_subscription(m.CreateSubscriptionDetails(topic_id=topic, compartment_id=COMP, protocol="EMAIL",
                                                       endpoint="ops@example.com"))

    r = dp.publish_message(topic, m.MessageDetails(title="disk", body=json.dumps({"used": 91})), message_type="JSON").data
    assert r.message_id.startswith("ocid1.onsmessage.") and r.time_stamp
    end = time.time() + 5
    while not seen and time.time() < end:
        time.sleep(0.05)
    time.sleep(0.2)
    srv.shutdown()
    assert len(seen) == 1
    headers, body = seen[0]
    assert json.loads(body) == {"used": 91}
    assert headers["X-OCI-NS-MessageId"] == r.message_id and headers["X-OCI-NS-Title"] == "disk"

    with pytest.raises(oci.exceptions.ServiceError) as e:
        dp.publish_message("ocid1.onstopic.oc1..missing", m.MessageDetails(body="x"))
    assert e.value.status == 404
