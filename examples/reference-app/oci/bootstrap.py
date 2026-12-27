"""Gives the identity that runs Terraform and the checks the run of the tenancy.

A real tenancy does this with its Administrators group. MCLE models IAM only once a policy
exists, and from then on judges every caller, the administrator too; its built-in user cannot
join a group, so it is named in a policy.
"""

import os

import oci

config = oci.config.from_file(os.environ["OCI_CONFIG_FILE"])
oci.identity.IdentityClient(config).create_policy(
    oci.identity.models.CreatePolicyDetails(
        compartment_id=config["tenancy"],
        name="local-administrator",
        description="The local administrator",
        statements=[f"Allow any-user to manage all-resources in tenancy where request.user.id = '{config['user']}'"],
    )
)
