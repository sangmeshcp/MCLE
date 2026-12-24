# verifies(L2): azure/keyvaultdata: SetCertificateContacts, GetCertificateContacts, DeleteCertificateContacts
"""Certificate contacts of a vault."""
import uuid

import pytest
from azure.core.exceptions import ResourceNotFoundError
from azure.keyvault.certificates import CertificateClient, CertificateContact

from test_azure_keyvault_keys import _Token


def test_contacts(mcle_https):
    url, bundle = mcle_https
    client = CertificateClient(url, _Token(), connection_verify=bundle, verify_challenge_resource=False)
    email = f"{uuid.uuid4().hex[:8]}@example.com"
    client.set_contacts([CertificateContact(email=email, name="a"), CertificateContact(email="b@example.com")])
    assert [(c.email, c.name) for c in client.get_contacts()] == [(email, "a"), ("b@example.com", None)]
    client.set_contacts([CertificateContact(email=email)])
    assert [c.email for c in client.get_contacts()] == [email]
    assert [c.email for c in client.delete_contacts()] == [email]
    for call in (client.get_contacts, client.delete_contacts):
        with pytest.raises(ResourceNotFoundError):
            call()
