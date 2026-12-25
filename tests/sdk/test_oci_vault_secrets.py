# verifies(L2): oci/vault: CreateSecret, GetSecret, UpdateSecret, ListSecretVersions, GetSecretVersion, ScheduleSecretVersionDeletion, CancelSecretVersionDeletion, ScheduleSecretDeletion, CancelSecretDeletion
# verifies(L2): oci/vault: ListSecrets
# verifies(L2): oci/secrets: GetSecretBundle, GetSecretBundleByName, ListSecretBundleVersions
import base64
import uuid
from urllib.parse import urlparse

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
    return (oci.key_management.KmsVaultClient(cfg, **kw), oci.key_management.KmsManagementClient(cfg, **kw),
            oci.vault.VaultsClient(cfg, **kw), oci.secrets.SecretsClient(cfg, **kw))


def b64(s):
    return base64.b64encode(s.encode()).decode()


def plain(bundle):
    return base64.b64decode(bundle.secret_bundle_content.content).decode()


def test_secret_versions_and_bundles(clients):
    kv, km, vaults, secrets = clients
    kmsm = oci.key_management.models
    vm = oci.vault.models
    vault = kv.create_vault(kmsm.CreateVaultDetails(compartment_id=COMP, display_name="v", vault_type="DEFAULT")).data
    km.base_client.session.headers["Host"] = urlparse(vault.management_endpoint).netloc
    key = km.create_key(kmsm.CreateKeyDetails(compartment_id=COMP, display_name="k",
                                              key_shape=kmsm.KeyShape(algorithm="AES", length=32))).data

    def content(text, name=None, stage=None):
        return vm.Base64SecretContentDetails(content=b64(text), name=name, stage=stage)

    s = vaults.create_secret(vm.CreateSecretDetails(compartment_id=COMP, vault_id=vault.id, key_id=key.id,
                                                    secret_name="db", metadata={"env": "dev"},
                                                    secret_content=content("one", "v1"))).data
    assert s.lifecycle_state == "ACTIVE" and s.current_version_number == 1
    assert plain(secrets.get_secret_bundle(s.id).data) == "one"

    vaults.update_secret(s.id, vm.UpdateSecretDetails(secret_content=content("two", "v2", "PENDING")))
    assert plain(secrets.get_secret_bundle(s.id).data) == "one"
    pending = secrets.get_secret_bundle(s.id, stage="PENDING").data
    assert plain(pending) == "two" and pending.version_number == 2 and pending.version_name == "v2"
    assert pending.metadata == {"env": "dev"}

    u = vaults.update_secret(s.id, vm.UpdateSecretDetails(current_version_number=2)).data
    assert u.current_version_number == 2
    assert plain(secrets.get_secret_bundle(s.id).data) == "two"
    assert plain(secrets.get_secret_bundle(s.id, stage="PREVIOUS").data) == "one"
    assert plain(secrets.get_secret_bundle(s.id, version_number=1).data) == "one"
    assert plain(secrets.get_secret_bundle(s.id, secret_version_name="v1").data) == "one"
    by_name = secrets.get_secret_bundle_by_name(secret_name="db", vault_id=vault.id).data
    assert by_name.secret_id == s.id and plain(by_name) == "two"

    vaults.update_secret(s.id, vm.UpdateSecretDetails(secret_content=content("three")))
    summary = {v.version_number: v.stages for v in vaults.list_secret_versions(s.id).data}
    assert summary == {3: ["CURRENT", "LATEST"], 2: ["PREVIOUS"], 1: ["DEPRECATED"]}
    assert {v.version_number: v.stages for v in secrets.list_secret_bundle_versions(s.id).data} == summary
    assert vaults.get_secret_version(s.id, 3).data.stages == ["CURRENT", "LATEST"]

    with pytest.raises(oci.exceptions.ServiceError) as e:
        vaults.schedule_secret_version_deletion(s.id, 3, vm.ScheduleSecretVersionDeletionDetails(
            time_of_deletion="2030-01-01T00:00:00.000Z"))
    assert e.value.status == 400
    vaults.schedule_secret_version_deletion(s.id, 1, vm.ScheduleSecretVersionDeletionDetails(
        time_of_deletion="2030-01-01T00:00:00.000Z"))
    assert vaults.get_secret_version(s.id, 1).data.time_of_deletion is not None
    vaults.cancel_secret_version_deletion(s.id, 1)
    assert vaults.get_secret_version(s.id, 1).data.time_of_deletion is None

    vaults.schedule_secret_deletion(s.id, vm.ScheduleSecretDeletionDetails(
        time_of_deletion="2030-01-01T00:00:00.000Z"))
    assert vaults.get_secret(s.id).data.lifecycle_state == "PENDING_DELETION"
    with pytest.raises(oci.exceptions.ServiceError) as e:
        vaults.update_secret(s.id, vm.UpdateSecretDetails(description="x"))
    assert e.value.status == 409
    vaults.cancel_secret_deletion(s.id)
    assert vaults.get_secret(s.id).data.lifecycle_state == "ACTIVE"

    with pytest.raises(oci.exceptions.ServiceError) as e:
        secrets.get_secret_bundle(s.id, version_number=9)
    assert e.value.status == 404


def test_list_secrets(clients):
    kv, km, vaults, _ = clients
    kmsm = oci.key_management.models
    vm = oci.vault.models
    comp = f"ocid1.compartment.oc1..{uuid.uuid4().hex[:8]}"
    vault = kv.create_vault(kmsm.CreateVaultDetails(compartment_id=comp, display_name="v", vault_type="DEFAULT")).data
    km.base_client.session.headers["Host"] = urlparse(vault.management_endpoint).netloc
    key = km.create_key(kmsm.CreateKeyDetails(compartment_id=comp, display_name="k",
                                              key_shape=kmsm.KeyShape(algorithm="AES", length=32))).data
    ids = {}
    for name in ("charlie", "alpha", "bravo"):
        content = vm.Base64SecretContentDetails(content=base64.b64encode(b"x").decode())
        ids[name] = vaults.create_secret(vm.CreateSecretDetails(
            compartment_id=comp, vault_id=vault.id, key_id=key.id, secret_name=name, secret_content=content)).data.id

    def names(**kw):
        return [s.secret_name for s in vaults.list_secrets(comp, **kw).data]

    assert names(sort_by="NAME", sort_order="ASC") == ["alpha", "bravo", "charlie"]
    assert names(name="bravo") == ["bravo"]
    assert names(vault_id="ocid1.vault.oc1..other") == []
    first = vaults.list_secrets(comp, limit=2, sort_by="NAME", sort_order="ASC")
    assert [s.secret_name for s in first.data] == ["alpha", "bravo"] and first.has_next_page
    assert names(limit=2, page=first.next_page, sort_by="NAME", sort_order="ASC") == ["charlie"]
    vaults.schedule_secret_deletion(ids["alpha"], vm.ScheduleSecretDeletionDetails())
    assert names(lifecycle_state="PENDING_DELETION") == ["alpha"]
    assert vaults.list_secrets(comp + "x").data == []
