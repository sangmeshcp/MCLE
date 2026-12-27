"""Makes the identity that runs Terraform and the checks the project's owner.

A real project already has one. MCLE models IAM only once a policy exists, and from then on
judges every caller, the administrator too.
"""

import os

from google.cloud import resourcemanager_v3
from google.iam.v1 import policy_pb2
from google.oauth2.credentials import Credentials

projects = resourcemanager_v3.ProjectsClient(
    credentials=Credentials(os.environ["GOOGLE_OAUTH_ACCESS_TOKEN"]), transport="rest"
)
project = f"projects/{os.environ['GOOGLE_CLOUD_PROJECT']}"
policy = projects.get_iam_policy(resource=project)
# The identity MCLE gives the token that `mcle` hands to Terraform.
admin = f"serviceAccount:default@{os.environ['GOOGLE_CLOUD_PROJECT']}.iam.gserviceaccount.com"
policy.bindings.append(policy_pb2.Binding(role="roles/owner", members=[admin]))
projects.set_iam_policy(request={"resource": project, "policy": policy})
