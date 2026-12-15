# verifies(L2): ibm/vpcmetadata: create_access_token, create_iam_token, create_access_token_v2, create_iam_token_v2
import base64
import json

import pytest
from ibm_cloud_sdk_core import ApiException
from ibm_cloud_sdk_core.authenticators import (ContainerAuthenticator, IAMAssumeAuthenticator,
                                               VPCInstanceAuthenticator)
from ibm_platform_services import ResourceControllerV2


def created_by(mcle, auth, name):
    rc = ResourceControllerV2(authenticator=auth)
    rc.set_service_url(mcle)
    return rc.create_resource_instance(name=name, target="us-south", resource_group="rg1",
                                       resource_plan_id="plan-x").get_result()["created_by"]


def unsigned_jwt(claims):
    enc = lambda d: base64.urlsafe_b64encode(json.dumps(d).encode()).rstrip(b"=").decode()
    return f"{enc({'alg': 'none'})}.{enc(claims)}."


@pytest.mark.parametrize("version", ["2022-03-01", "2025-08-26"])
def test_vpc_instance_identity(mcle, version):
    auth = VPCInstanceAuthenticator(iam_profile_id="Profile-app", url=mcle)
    if hasattr(auth.token_manager, "set_service_version"):
        auth.token_manager.set_service_version(version)
    elif version != "2022-03-01":
        pytest.skip("this ibm-cloud-sdk-core always requests metadata version 2022-03-01")
    assert created_by(mcle, auth, f"vpc-{version}") == "iam-Profile-app"
    assert created_by(mcle, VPCInstanceAuthenticator(url=mcle), f"vpc-default-{version}").startswith("iam-Profile-")


def test_container_cr_token_for_trusted_profile(mcle, tmp_path):
    cr = tmp_path / "cr-token"
    cr.write_text(unsigned_jwt({"iss": "https://token.actions.githubusercontent.com", "sub": "repo:o/r:ref:refs/heads/main"}))
    auth = ContainerAuthenticator(cr_token_filename=str(cr), iam_profile_name="ci", url=mcle)
    assert created_by(mcle, auth, "cr") == "iam-Profile-ci"

    cr.write_text("not-a-jwt")
    with pytest.raises(ApiException) as e:
        created_by(mcle, ContainerAuthenticator(cr_token_filename=str(cr), iam_profile_name="ci", url=mcle), "bad")
    assert e.value.status_code == 400


def test_assume_trusted_profile(mcle):
    auth = IAMAssumeAuthenticator("any-api-key", iam_profile_id="Profile-target", url=mcle)
    assert created_by(mcle, auth, "assume") == "iam-Profile-target"
