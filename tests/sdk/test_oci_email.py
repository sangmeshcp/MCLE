# verifies(L2): oci/email: CreateSender, GetSender, ListSenders, UpdateSender, DeleteSender, ChangeSenderCompartment
# verifies(L2): oci/email: CreateEmailDomain, GetEmailDomain, ListEmailDomains, UpdateEmailDomain, DeleteEmailDomain, ChangeEmailDomainCompartment
# verifies(L2): oci/email: CreateSuppression, GetSuppression, ListSuppressions, DeleteSuppression
# verifies(L2): oci/email: SubmitEmail, SubmitRawEmail
# verifies(L2): oci/email: GetWorkRequest, ListWorkRequestErrors, ListWorkRequestLogs
import json
import urllib.request
import uuid

import oci
import pytest
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa

M = oci.email.models
D = oci.email_data_plane.models
FINGERPRINT = "aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99"


def mailbox(url):
    return json.load(urllib.request.urlopen(f"{url}/_mcle/mailbox?cloud=oci"))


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
    return oci.email.EmailClient(cfg, **kw), oci.email_data_plane.EmailDPClient(cfg, **kw)


@pytest.fixture
def comp():
    return "ocid1.compartment.oc1.." + uuid.uuid4().hex[:8]


def test_resources(clients, comp):
    cp, _ = clients
    other = comp + "x"
    sender = cp.create_sender(M.CreateSenderDetails(compartment_id=comp, email_address="App@send.example")).data
    assert sender.email_address == "app@send.example" and sender.lifecycle_state == "ACTIVE"
    with pytest.raises(oci.exceptions.ServiceError) as e:
        cp.create_sender(M.CreateSenderDetails(compartment_id=comp, email_address="app@send.example"))
    assert e.value.status == 409
    assert cp.get_sender(sender.id).data.compartment_id == comp
    assert [s.id for s in cp.list_senders(comp).data] == [sender.id]
    cp.update_sender(sender.id, M.UpdateSenderDetails(freeform_tags={"a": "1"}))
    cp.change_sender_compartment(sender.id, M.ChangeSenderCompartmentDetails(compartment_id=other))
    assert cp.get_sender(sender.id).data.compartment_id == other
    cp.delete_sender(sender.id)
    with pytest.raises(oci.exceptions.ServiceError) as e:
        cp.get_sender(sender.id)
    assert e.value.status == 404

    created = cp.create_email_domain(M.CreateEmailDomainDetails(compartment_id=comp, name="send.example"))
    domain = created.data
    work = created.headers["opc-work-request-id"]
    assert cp.get_work_request(work).data.status == "SUCCEEDED"
    assert cp.list_work_request_errors(work).data.items == []
    assert cp.list_work_request_logs(work).data.items == []
    assert cp.get_email_domain(domain.id).data.name == "send.example"
    assert [d.name for d in cp.list_email_domains(comp).data.items] == ["send.example"]
    cp.update_email_domain(domain.id, M.UpdateEmailDomainDetails(description="d"))
    cp.change_email_domain_compartment(domain.id, M.ChangeEmailDomainCompartmentDetails(compartment_id=other))
    cp.delete_email_domain(domain.id)

    address = f"{uuid.uuid4().hex[:8]}@gone.example"
    made = cp.create_suppression(M.CreateSuppressionDetails(compartment_id=comp, email_address=address)).data
    assert made.reason == "MANUAL" and cp.get_suppression(made.id).data.email_address == address
    assert address in [s.email_address for s in cp.list_suppressions(comp).data]
    cp.delete_suppression(made.id)


def test_submit(mcle, clients, comp):
    cp, dp = clients
    sender = f"{uuid.uuid4().hex[:8]}@send.example"
    blocked = f"{uuid.uuid4().hex[:8]}@gone.example"
    details = D.SubmitEmailDetails(
        sender=D.Sender(sender_address=D.EmailAddress(email=sender, name="App"), compartment_id=comp),
        recipients=D.Recipients(to=[D.EmailAddress(email="a@x.io")], bcc=[D.EmailAddress(email=blocked)]),
        subject="Welcome", body_text="hello", header_fields={"X-App": "one"})
    with pytest.raises(oci.exceptions.ServiceError) as e:
        dp.submit_email(details)
    assert e.value.status == 400
    cp.create_sender(M.CreateSenderDetails(compartment_id=comp, email_address=sender))
    cp.create_suppression(M.CreateSuppressionDetails(compartment_id=comp, email_address=blocked))
    sent = dp.submit_email(details).data
    assert [r.email for r in sent.suppressed_recipients] == [blocked] and sent.envelope_id
    (row,) = [r for r in mailbox(mcle) if r["id"] == sent.message_id]
    assert (row["service"], row["subject"], row["text"]) == ("email", "Welcome", "hello")
    assert [r["outcome"] for r in row["recipients"]] == ["delivered", "suppressed"]

    mime = f"From: {sender}\r\nTo: b@x.io\r\nSubject: Raw\r\n\r\nbody".encode()
    raw = dp.submit_raw_email(content_type="message/rfc822", compartment_id=comp, sender=sender,
                              recipients="b@x.io", raw_message=mime).data
    (row,) = [r for r in mailbox(mcle) if r["id"] == raw.message_id]
    assert (row["subject"], row["text"], row["to"]) == ("Raw", "body", ["b@x.io"])
    assert row["raw"]

    injected = D.SubmitEmailDetails(sender=details.sender, subject="a\r\nBcc: e@x.io", body_text="x",
                                    recipients=D.Recipients(to=[D.EmailAddress(email="a@x.io")]))
    with pytest.raises(oci.exceptions.ServiceError) as e:
        dp.submit_email(injected)
    assert e.value.status == 400
