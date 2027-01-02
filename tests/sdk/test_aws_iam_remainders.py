# verifies(L2): aws/iam: ChangePassword, GenerateCredentialReport, GetCredentialReport, GetAccountAuthorizationDetails
# verifies(L2): aws/iam: CreateServiceSpecificCredential, DeleteServiceSpecificCredential, ResetServiceSpecificCredential, UpdateServiceSpecificCredential, ListServiceSpecificCredentials
import contextlib
import json

from conftest import start
from test_aws_apigatewayv2 import client, code

DOC = json.dumps({"Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Action": "s3:*", "Resource": "*"}]})


def test_service_credentials_report_and_details():
    with contextlib.contextmanager(start)() as url:
        iam = client(url, "iam")
        iam.create_user(UserName="u")
        c = iam.create_service_specific_credential(UserName="u", ServiceName="codecommit.amazonaws.com")["ServiceSpecificCredential"]
        at = dict(UserName="u", ServiceSpecificCredentialId=c["ServiceSpecificCredentialId"])
        new = iam.reset_service_specific_credential(**at)["ServiceSpecificCredential"]
        assert new["ServicePassword"] != c["ServicePassword"]
        iam.update_service_specific_credential(**at, Status="Inactive")
        listed = iam.list_service_specific_credentials(UserName="u")["ServiceSpecificCredentials"]
        assert [x["Status"] for x in listed] == ["Inactive"] and "ServicePassword" not in listed[0]
        iam.create_service_specific_credential(UserName="u", ServiceName="codecommit.amazonaws.com")
        assert code(lambda: iam.create_service_specific_credential(UserName="u", ServiceName="codecommit.amazonaws.com")) == "LimitExceeded"
        assert code(lambda: iam.delete_user(UserName="u")) == "DeleteConflict"
        iam.delete_service_specific_credential(**at)
        assert len(iam.list_service_specific_credentials(UserName="u")["ServiceSpecificCredentials"]) == 1

        assert code(iam.get_credential_report) == "ReportNotPresent"
        assert iam.generate_credential_report()["State"] == "STARTED"
        assert iam.generate_credential_report()["State"] == "COMPLETE"
        rows = iam.get_credential_report()["Content"].decode().splitlines()
        assert rows[0].startswith("user,arn,") and any(r.startswith("u,") for r in rows)
        assert len(rows[0].split(",")) == len(rows[1].split(",")) == len(rows[2].split(","))

        iam.create_group(GroupName="g")
        iam.add_user_to_group(GroupName="g", UserName="u")
        iam.put_user_policy(UserName="u", PolicyName="p", PolicyDocument=DOC)
        iam.create_role(RoleName="r", AssumeRolePolicyDocument=DOC)
        arn = iam.create_policy(PolicyName="m", PolicyDocument=DOC)["Policy"]["Arn"]
        iam.attach_role_policy(RoleName="r", PolicyArn=arn)
        all_ = iam.get_account_authorization_details()
        user = all_["UserDetailList"][0]
        assert user["GroupList"] == ["g"] and user["UserPolicyList"][0]["PolicyDocument"]["Statement"]
        assert all_["RoleDetailList"][0]["AttachedManagedPolicies"][0]["PolicyArn"] == arn
        assert all_["Policies"][0]["PolicyVersionList"][0]["IsDefaultVersion"] is True
        only = iam.get_account_authorization_details(Filter=["Group"])
        assert only["GroupDetailList"][0]["GroupName"] == "g" and only["UserDetailList"] == []
        page = iam.get_account_authorization_details(MaxItems=1)
        assert page["IsTruncated"] and page["Marker"]


def test_change_password():
    with contextlib.contextmanager(start)() as url:
        iam = client(url, "iam")
        iam.create_user(UserName="p")
        iam.create_login_profile(UserName="p", Password="first-password")
        key = iam.create_access_key(UserName="p")["AccessKey"]
        mine = client(url, "iam", aws_access_key_id=key["AccessKeyId"], aws_secret_access_key=key["SecretAccessKey"])
        assert code(lambda: mine.change_password(OldPassword="wrong", NewPassword="second-password")) == "AccessDenied"
        iam.update_account_password_policy(MinimumPasswordLength=20)
        assert code(lambda: mine.change_password(OldPassword="first-password", NewPassword="short")) == "PasswordPolicyViolation"
        mine.change_password(OldPassword="first-password", NewPassword="second-password-long-enough")
        mine.change_password(OldPassword="second-password-long-enough", NewPassword="third-password-long-enough")
