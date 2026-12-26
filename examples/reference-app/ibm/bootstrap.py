"""Gives the identity that runs Terraform and the checks the run of the account.

On IBM Cloud the account owner has this already. MCLE models IAM only once a policy exists,
and from then on judges every caller, the administrator too.
"""

import base64
import json
import os

from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_platform_services import IamPolicyManagementV1

authenticator = IAMAuthenticator(os.environ["IBMCLOUD_API_KEY"])
claims = authenticator.token_manager.get_token().split(".")[1]
claims = json.loads(base64.urlsafe_b64decode(claims + "=" * (-len(claims) % 4)))

IamPolicyManagementV1(authenticator=authenticator).create_policy(
    type="access",
    subjects=[{"attributes": [{"name": "iam_id", "value": claims["iam_id"]}]}],
    roles=[{"role_id": "crn:v1:bluemix:public:iam::::role:Administrator"}],
    resources=[{"attributes": [{"name": "accountId", "value": claims["account"]["bss"]}]}],
)
