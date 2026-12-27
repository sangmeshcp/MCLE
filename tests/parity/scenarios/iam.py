"""IAM: one role that no service can assume, with no permissions.

verifies(L3): aws/iam: CreateRole, GetRole!NoSuchEntity, DeleteRole
"""

import json

import boto3

from common import PREFIX, REGION, Cleanup, expect_error

NOBODY = json.dumps({"Version": "2012-10-17", "Statement": [
    {"Effect": "Deny", "Principal": {"Service": "ec2.amazonaws.com"}, "Action": "sts:AssumeRole"}]})


def main():
    iam = boto3.client("iam", region_name=REGION)
    role = f"{PREFIX}-role"
    with Cleanup() as cleanup:
        iam.create_role(RoleName=role, AssumeRolePolicyDocument=NOBODY,
                        Tags=[{"Key": "run", "Value": PREFIX}])
        cleanup.add(f"role {role}", iam.delete_role, RoleName=role)
        iam.get_role(RoleName=role)
        iam.delete_role(RoleName=role)
        cleanup.done(f"role {role}")
        expect_error("NoSuchEntity", iam.get_role, RoleName=role)


if __name__ == "__main__":
    main()
