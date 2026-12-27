# verifies(L2): aws/sts: GetSessionToken, AssumeRole
"""MFA condition keys, following the IAM user guide's "Configuring MFA-protected API access"."""
import json

import pytest
import requests
from botocore.exceptions import ClientError

from conftest import start
from test_aws_iam_credentials import client, code, pair, totp


@pytest.fixture(scope="module")
def url():
    yield from start({"MCLE_IAM": "enforce", "MCLE_CLOCK": "fixed:2026-01-01T10:00:00Z"})


NOW = 1767261600  # the fixed clock above
PRESENT = "aws:MultiFactorAuthPresent"
AGE = "aws:MultiFactorAuthAge"


def document(*statements):
    return json.dumps({"Version": "2012-10-17", "Statement": list(statements)})


def statement(action, condition=None, effect="Allow", **extra):
    out = {"Effect": effect, "Action": action, **(extra or {"Resource": "*"})}
    if condition:
        out["Condition"] = condition
    return out


class User:
    """An IAM user with a virtual MFA device and the given statements."""

    def __init__(self, url, name, *statements):
        iam = client(url, "iam")
        self.url = url
        iam.create_user(UserName=name)
        iam.put_user_policy(UserName=name, PolicyName="p", PolicyDocument=document(*statements))
        device = iam.create_virtual_mfa_device(VirtualMFADeviceName=name)["VirtualMFADevice"]
        self.serial, self.seed = device["SerialNumber"], device["Base32StringSeed"]
        # `pair` reads the real clock; the codes have to be those of the emulator's.
        codes = {"AuthenticationCode1": totp(self.seed, NOW - 30), "AuthenticationCode2": totp(self.seed, NOW)}
        iam.enable_mfa_device(UserName=name, SerialNumber=self.serial, **codes)
        key = iam.create_access_key(UserName=name)["AccessKey"]
        self.long_term = (key["AccessKeyId"], key["SecretAccessKey"])

    def client(self, service, session=None):
        if session is None:
            return client(self.url, service, *self.long_term)
        return client(self.url, service, session["AccessKeyId"], session["SecretAccessKey"], session["SessionToken"])

    def mfa(self, at=NOW):
        return {"SerialNumber": self.serial, "TokenCode": totp(self.seed, at)}

    def bad_mfa(self):
        near = {totp(self.seed, NOW + s * 30) for s in range(-3, 4)}
        return {"SerialNumber": self.serial, "TokenCode": next(f"{n:06}" for n in range(10) if f"{n:06}" not in near)}

    def session(self, mfa=True):
        return self.client("sts").get_session_token(**(self.mfa() if mfa else {}))["Credentials"]


def role(url, name, condition, *statements):
    iam = client(url, "iam")
    trust = statement("sts:AssumeRole", condition, Principal={"AWS": "*"})
    arn = iam.create_role(RoleName=name, AssumeRolePolicyDocument=document(trust))["Role"]["Arn"]
    if statements:
        iam.put_role_policy(RoleName=name, PolicyName="p", PolicyDocument=document(*statements))
    return arn


def works(call):
    try:
        call()
    except ClientError as e:
        assert e.response["Error"]["Code"] == "AccessDenied", e
        return False
    return True


def test_assume_role_against_an_mfa_trust_policy(url):
    ann = User(url, "ann", statement(["sts:AssumeRole", "sqs:ListQueues"]))
    arn = role(url, "guarded", {"Bool": {PRESENT: "true"}, "NumericLessThan": {AGE: 1}},
               statement("sqs:ListQueues"),
               statement("sqs:ListQueues", {"Bool": {PRESENT: "true"}}, "Deny"))
    sts = ann.client("sts")
    assume = lambda **mfa: sts.assume_role(RoleArn=arn, RoleSessionName="s1", **mfa)
    assert code(assume) == "AccessDenied"
    assert code(assume, **ann.bad_mfa()) == "AccessDenied"
    assert code(assume, **ann.mfa(NOW - 3600)) == "AccessDenied"
    assert code(assume, SerialNumber=ann.serial + "x", TokenCode=ann.mfa()["TokenCode"]) == "AccessDenied"

    given = ann.mfa()
    ok = sts.assume_role(RoleArn=arn, RoleSessionName="s2", **given)
    # Neither the code nor its serial is kept with the decision.
    explained = requests.get(f"{url}/_mcle/iam/explain",
                             params={"request_id": ok["ResponseMetadata"]["RequestId"]}).text
    assert "sts:AssumeRole" in explained
    assert "mcle:secret" not in explained and given["TokenCode"] not in explained and ann.serial not in explained
    # The role's credentials carry no MFA information, so the Deny above does not apply to them.
    assert works(ann.client("sqs", ok["Credentials"]).list_queues)


def test_role_credentials_fail_an_mfa_condition(url):
    bob = User(url, "bob", statement(["sts:AssumeRole"]))
    arn = role(url, "open", None, statement("sqs:ListQueues", {"Bool": {PRESENT: "true"}}))
    for mfa in ({}, bob.mfa()):
        creds = bob.client("sts").assume_role(RoleArn=arn, RoleSessionName="s1", **mfa)["Credentials"]
        assert not works(bob.client("sqs", creds).list_queues)
    # A code is checked even where the trust policy does not ask for one.
    assert code(bob.client("sts").assume_role, RoleArn=arn, RoleSessionName="s2", **bob.bad_mfa()) == "AccessDenied"
    # Nor do they come from the session that asked for the role.
    guarded = role(url, "session-only", {"Bool": {PRESENT: "true"}},
                   statement("sqs:ListQueues", {"Bool": {PRESENT: "true"}}))
    creds = bob.client("sts", bob.session()).assume_role(RoleArn=guarded, RoleSessionName="s3")["Credentials"]
    assert not works(bob.client("sqs", creds).list_queues)


def test_get_session_token_as_in_the_guide(url):
    """Stopping and terminating instances is allowed only with MFA."""
    sofia = User(url, "sofia", statement(["ec2:RunInstances", "ec2:DescribeInstances"]),
                 statement("ec2:TerminateInstances", {"Bool": {PRESENT: "true"}}))
    instance = sofia.client("ec2").run_instances(ImageId="ami-12345678", MinCount=1, MaxCount=1)
    iid = instance["Instances"][0]["InstanceId"]
    terminate = lambda session: lambda: sofia.client("ec2", session).terminate_instances(InstanceIds=[iid])
    assert not works(terminate(None))
    assert not works(terminate(sofia.session(mfa=False)))
    assert works(terminate(sofia.session()))
    assert code(sofia.client("sts").get_session_token, **sofia.bad_mfa()) == "AccessDenied"


@pytest.mark.parametrize("name,operator,denied", [
    # long-term keys, session without MFA, session with MFA
    ("ifexists", "BoolIfExists", (True, True, False)),
    ("plain", "Bool", (False, True, False)),
])
def test_deny_without_mfa(url, name, operator, denied):
    user = User(url, name, statement("sqs:ListQueues"),
                statement("sqs:ListQueues", {operator: {PRESENT: "false"}}, "Deny"))
    sessions = (None, user.session(mfa=False), user.session())
    assert tuple(not works(user.client("sqs", s).list_queues) for s in sessions) == denied


def test_null_tells_long_term_keys_apart(url):
    user = User(url, "nul", statement("sqs:ListQueues"),
                statement("sqs:ListQueues", {"Null": {AGE: "true"}}, "Deny"))
    assert not works(user.client("sqs").list_queues)
    assert not works(user.client("sqs", user.session(mfa=False)).list_queues)
    assert works(user.client("sqs", user.session()).list_queues)


def test_the_trust_policy_decides_who_assumes(url):
    """Judged in enforce mode even without MFA: an identity policy alone is not enough."""
    cy = User(url, "cy", statement("sts:AssumeRole"))
    iam = client(url, "iam")
    me = "arn:aws:iam::000000000000:user/cy"

    def made(name, principal, condition=None):
        trust = statement("sts:AssumeRole", condition, Principal=principal)
        return iam.create_role(RoleName=name, AssumeRolePolicyDocument=document(trust))["Role"]["Arn"]

    def assume(arn, user=cy, **kwargs):
        return works(lambda: user.client("sts").assume_role(RoleArn=arn, RoleSessionName="s1", **kwargs))

    assert not assume(made("lambda-only", {"Service": "lambda.amazonaws.com"}))
    assert not assume(made("other-user", {"AWS": me + "x"}))
    by_account = made("by-account", {"AWS": "000000000000"})
    assert assume(by_account)
    # Named by ARN, a user in the role's account needs no policy of their own.
    dee = User(url, "dee", statement("sqs:ListQueues"))
    assert assume(made("names-dee", {"AWS": "arn:aws:iam::000000000000:user/dee"}), dee)
    assert not assume(by_account, dee)
    external = made("external", {"AWS": "000000000000"}, {"StringEquals": {"sts:ExternalId": "xyz"}})
    assert assume(external, ExternalId="xyz")
    assert not assume(external, ExternalId="abc")
    assert not assume(external)


def test_a_trust_policy_can_deny_one_session(url):
    eve = User(url, "eve", statement("sts:AssumeRole"))
    role(url, "first", None, statement("sts:AssumeRole"))
    first = "arn:aws:iam::000000000000:role/first"
    session = "arn:aws:sts::000000000000:assumed-role/first/blocked"
    trust = document(statement("sts:AssumeRole", Principal={"AWS": first}),
                     statement("sts:AssumeRole", effect="Deny", Principal={"AWS": session}))
    second = client(url, "iam").create_role(RoleName="second", AssumeRolePolicyDocument=trust)["Role"]["Arn"]

    def chained(name):
        creds = eve.client("sts").assume_role(RoleArn=first, RoleSessionName=name)["Credentials"]
        return works(lambda: eve.client("sts", creds).assume_role(RoleArn=second, RoleSessionName="s1"))

    assert chained("allowed")
    assert not chained("blocked")


def test_mfa_age_runs_out(url):
    """Last in the file: it moves the module's clock."""
    user = User(url, "old", statement("sqs:ListQueues", {"NumericLessThan": {AGE: 600}}))
    session = user.session()
    assert works(user.client("sqs", session).list_queues)
    requests.post(f"{url}/_mcle/clock/advance", json={"ms": 599_000}).raise_for_status()
    assert works(user.client("sqs", session).list_queues)
    requests.post(f"{url}/_mcle/clock/advance", json={"ms": 1_000}).raise_for_status()
    assert not works(user.client("sqs", session).list_queues)
