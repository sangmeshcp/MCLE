# verifies(L2): oci/mysql: CreateDbSystem, GetDbSystem, ListDbSystems, UpdateDbSystem, DeleteDbSystem, StartDbSystem, StopDbSystem, ListShapes, ListVersions
import uuid

import oci
import pytest
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa

FINGERPRINT = "aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99"
M = oci.mysql.models


@pytest.fixture
def clients(mcle, tmp_path):
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    key_file = tmp_path / "key.pem"
    key_file.write_bytes(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.TraditionalOpenSSL,
                                           serialization.NoEncryption()))
    cfg = {"region": "us-ashburn-1", "tenancy": "ocid1.tenancy.oc1..t", "user": "ocid1.user.oc1..u",
           "fingerprint": FINGERPRINT, "key_file": str(key_file)}
    signer = oci.signer.Signer(cfg["tenancy"], cfg["user"], FINGERPRINT, str(key_file))
    return {"db": oci.mysql.DbSystemClient(cfg, signer=signer, service_endpoint=mcle),
            "meta": oci.mysql.MysqlaasClient(cfg, signer=signer, service_endpoint=mcle),
            "net": oci.core.VirtualNetworkClient(cfg, signer=signer, service_endpoint=mcle)}


@pytest.fixture
def comp():
    return "ocid1.compartment.oc1.." + uuid.uuid4().hex[:8]


def subnet(net, comp):
    vcn = net.create_vcn(oci.core.models.CreateVcnDetails(compartment_id=comp, cidr_block="10.0.0.0/16")).data
    return net.create_subnet(oci.core.models.CreateSubnetDetails(
        compartment_id=comp, vcn_id=vcn.id, cidr_block="10.0.1.0/24")).data.id


def test_db_system_lifecycle(clients, comp):
    mysql = clients["db"]
    d = mysql.create_db_system(M.CreateDbSystemDetails(
        compartment_id=comp, display_name="orders", shape_name="MySQL.VM.Standard.E4.1.8GB", subnet_id=subnet(clients["net"], comp),
        admin_username="admin", admin_password="Welcome_12345#", availability_domain="AD-1",
        data_storage_size_in_gbs=50, freeform_tags={"env": "t"})).data
    assert d.display_name == "orders" and d.compartment_id == comp and d.id.startswith("ocid1.mysqldbsystem.")
    assert d.shape_name == "MySQL.VM.Standard.E4.1.8GB" and d.lifecycle_state in ("CREATING", "ACTIVE")

    got = mysql.get_db_system(d.id).data
    assert got.id == d.id and got.lifecycle_state == "ACTIVE" and got.freeform_tags == {"env": "t"}
    assert got.endpoints and got.endpoints[0].port == 3306
    assert [x.id for x in mysql.list_db_systems(comp).data] == [d.id]
    assert mysql.list_db_systems(comp, display_name="other").data == []

    mysql.update_db_system(d.id, M.UpdateDbSystemDetails(display_name="orders-2", description="main", freeform_tags={"env": "p"}))
    up = mysql.get_db_system(d.id).data
    assert up.display_name == "orders-2" and up.description == "main" and up.freeform_tags == {"env": "p"}

    mysql.stop_db_system(d.id, M.StopDbSystemDetails(shutdown_type="SLOW"))
    assert mysql.get_db_system(d.id).data.lifecycle_state == "INACTIVE"
    mysql.start_db_system(d.id)
    assert mysql.get_db_system(d.id).data.lifecycle_state == "ACTIVE"

    mysql.delete_db_system(d.id)
    left = mysql.list_db_systems(comp).data
    assert not left or left[0].lifecycle_state in ("DELETING", "DELETED")


def test_shapes_versions_missing(clients, comp):
    meta, mysql = clients["meta"], clients["db"]
    shapes = meta.list_shapes(comp).data
    assert shapes and shapes[0].name.startswith("MySQL.")
    assert meta.list_shapes(comp, name="MySQL.VM.Standard.E4.1.8GB").data[0].name == "MySQL.VM.Standard.E4.1.8GB"
    versions = meta.list_versions(comp).data
    assert versions and versions[0].versions
    with pytest.raises(oci.exceptions.ServiceError) as e:
        mysql.get_db_system("ocid1.mysqldbsystem.oc1..nope")
    assert e.value.status == 404
