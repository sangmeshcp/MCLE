# verifies(L2): oci/functions: ChangeApplicationCompartment
# verifies(L2): oci/functions: CreateApplication, ListApplications, GetApplication, UpdateApplication, DeleteApplication, CreateFunction, ListFunctions, GetFunction, UpdateFunction, DeleteFunction, InvokeFunction
import base64
import json

import oci
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa

FINGERPRINT = "aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99"
COMP = "ocid1.compartment.oc1..c"
M = oci.functions.models


def _oci_clients(url, tmp_path):
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    key_file = tmp_path / "key.pem"
    key_file.write_bytes(
        key.private_bytes(
            serialization.Encoding.PEM,
            serialization.PrivateFormat.TraditionalOpenSSL,
            serialization.NoEncryption(),
        )
    )
    cfg = {
        "region": "us-ashburn-1",
        "tenancy": "ocid1.tenancy.oc1..t",
        "user": "ocid1.user.oc1..u",
        "fingerprint": FINGERPRINT,
        "key_file": str(key_file),
    }
    signer = oci.signer.Signer(cfg["tenancy"], cfg["user"], FINGERPRINT, str(key_file))
    mgmt = oci.functions.FunctionsManagementClient(cfg, signer=signer, service_endpoint=url)
    invoke = oci.functions.FunctionsInvokeClient(cfg, signer=signer, service_endpoint=url)
    return mgmt, invoke


def test_oci_functions_lifecycle_and_invoke(mcle, tmp_path):
    mgmt, invoke = _oci_clients(mcle, tmp_path)

    app = mgmt.create_application(
        M.CreateApplicationDetails(
            compartment_id=COMP,
            display_name="sdk-fn-app",
            subnet_ids=[],
            config={"GREETING": "hello"},
        )
    ).data
    assert app.display_name == "sdk-fn-app"

    fetched_app = mgmt.get_application(app.id).data
    assert fetched_app.id == app.id
    assert any(a.id == app.id for a in mgmt.list_applications(compartment_id=COMP).data)

    # Newer SDKs type the update response as empty (the API is asynchronous), so read it back.
    mgmt.update_application(
        app.id,
        M.UpdateApplicationDetails(config={"GREETING": "hi"}),
    )
    assert mgmt.get_application(app.id).data.config["GREETING"] == "hi"

    moved = "ocid1.compartment.oc1..moved"
    mgmt.change_application_compartment(
        app.id, oci.functions.models.ChangeApplicationCompartmentDetails(compartment_id=moved))
    assert mgmt.get_application(app.id).data.compartment_id == moved
    mgmt.change_application_compartment(
        app.id, oci.functions.models.ChangeApplicationCompartmentDetails(compartment_id=COMP))

    py_src = (
        "import os\n"
        "def handler(event, ctx):\n"
        "    return {'msg': f\"{os.environ['GREETING']} {event['who']}\", 'app': os.environ['FN_APP_NAME']}\n"
    )
    image = "data:text/x-python;base64," + base64.b64encode(py_src.encode()).decode()

    # Newer SDKs replaced the `image` argument with typed source details.
    if hasattr(M, "CreateContainerImageFunctionSourceDetails"):
        source = {"source_details": M.CreateContainerImageFunctionSourceDetails(image=image)}
    else:
        source = {"image": image}
    fn = mgmt.create_function(
        M.CreateFunctionDetails(
            application_id=app.id,
            display_name="sdk-greeter",
            memory_in_mbs=256,
            **source,
        )
    ).data
    assert fn.display_name == "sdk-greeter"
    assert mgmt.get_function(fn.id).data.id == fn.id
    assert any(f.id == fn.id for f in mgmt.list_functions(application_id=app.id).data)

    mgmt.update_function(
        fn.id,
        M.UpdateFunctionDetails(memory_in_mbs=512),
    )
    assert mgmt.get_function(fn.id).data.memory_in_mbs == 512

    resp = invoke.invoke_function(
        fn.id,
        invoke_function_body=json.dumps({"who": "oci-sdk"}).encode(),
    )
    payload = json.loads(resp.data.text)
    assert payload == {"msg": "hi oci-sdk", "app": "sdk-fn-app"}

    mgmt.delete_function(fn.id)
    mgmt.delete_application(app.id)
