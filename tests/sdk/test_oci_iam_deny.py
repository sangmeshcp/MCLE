# verifies(L2): oci/identity: CreatePolicy, UpdatePolicy
"""A deny statement beats any allow in its compartment and below, stays in force when its
condition cannot be judged, and a statement MCLE cannot parse is refused."""
import oci
import pytest
import requests

from conftest import start
from test_oci_iam import M, TENANCY
from test_oci_iam_compartments import Tenant, create, enforce

VCNS = "/20160918/vcns"
ALLOW = "Allow group {group} to manage all-resources in tenancy"


@pytest.fixture(scope="module")
def world(tmp_path_factory):
    for url in start():
        t = Tenant(url, tmp_path_factory.mktemp("keys"))
        app = t.compartment(TENANCY, "app")
        child = t.compartment(app, "child")
        other = t.compartment(TENANCY, "other")
        where = {"app": app, "child": child, "other": other}
        vcns = {k: create(t, VCNS, {"cidrBlock": "10.0.0.0/16"}, c) for k, c in where.items()}
        yield t, vcns


def reads(t, vcns, who):
    """The compartments whose VCN `who` can read."""
    enforce(t.url)
    try:
        return {k for k, v in vcns.items() if requests.get(f"{t.url}{VCNS}/{v}", auth=who).status_code == 200}
    finally:
        enforce(t.url, "audit")


@pytest.mark.parametrize("name,statement,left", [
    ("compartment", "Deny group {group} to read vcns in compartment app", {"other"}),
    ("child", "deny group {group} to inspect all-resources in compartment app:child", {"app", "other"}),
    ("family", "Deny group {group} to read virtual-network-family in tenancy", set()),
    ("permissions", "Deny group {group} to {{ VCN_READ, VCN_DELETE }} in compartment other", {"app", "child"}),
    ("any-user", "Deny any-user to read vcns in compartment other where request.principal.type = 'user'",
     {"app", "child"}),
    ("any-group", "Deny any-group to read vcns in compartment other where request.principal.type = 'user'",
     {"app", "child"}),
    ("domain", "Deny group 'Default'/'{group}' to read vcns in compartment other", {"app", "child"}),
    ("groups", "Deny group nobody, {group} to read vcns in compartment other", {"app", "child"}),
    # A higher verb leaves the lower ones alone.
    ("higher-verb", "Deny group {group} to manage vcns in tenancy", {"app", "child", "other"}),
    ("other-type", "Deny group {group} to read buckets in tenancy", {"app", "child", "other"}),
    ("false", "Deny group {group} to read vcns in tenancy where request.principal.type = 'instance'",
     {"app", "child", "other"}),
    ("unjudged", "Deny group {group} to read vcns in tenancy where request.utc-timestamp before '2000-01-01T00:00Z'",
     set()),
    ("unjudged-any", "Deny group {group} to read vcns in tenancy "
     "where any {{request.principal.type = 'instance', request.operation = 'GetVcn'}}", set()),
    ("unknown-type", "Deny group {group} to read no-such-family in tenancy", set()),
])
def test_deny(world, name, statement, left):
    t, vcns = world
    who = t.principal(f"deny-{name}", ALLOW, statement.replace("'{group}'", f"'deny-{name}'"))[1]
    try:
        assert reads(t, vcns, who) == left
    finally:
        # The next case must not inherit an `any-user` statement.
        for p in t.idc.list_policies(TENANCY).data:
            t.idc.delete_policy(p.id)


def test_administrators_are_exempt(world):
    t, vcns = world
    user = t.idc.create_user(M.CreateUserDetails(compartment_id=TENANCY, name="boss", description="d")).data
    group = t.idc.create_group(M.CreateGroupDetails(compartment_id=TENANCY, name="Administrators", description="d")).data
    t.idc.add_user_to_group(M.AddUserToGroupDetails(user_id=user.id, group_id=group.id))
    policy = t.idc.create_policy(M.CreatePolicyDetails(
        compartment_id=TENANCY, name="nobody-reads", description="d",
        statements=["Deny any-user to inspect all-resources in tenancy"])).data
    from test_oci_iam import signer
    try:
        assert reads(t, vcns, signer(t.tmp, user.id)[1]) == {"app", "child", "other"}
    finally:
        t.idc.delete_policy(policy.id)


# Forms Oracle's documentation shows.
VALID = [
    "Allow group A-Admins to manage all-resources in compartment Project-A",
    "Allow group A-Admins, B-Admins to manage all-resources in compartment Projects-A-and-B",
    "Allow group id ocid1.group.oc1..a, id ocid1.group.oc1..b to manage all-resources in compartment Project-A",
    "Allow group Domain-B/Domain-B-Admins to manage all-resources in compartment Project-B",
    "Allow group 'Default'/'My Admins' to read buckets in compartment id ocid1.compartment.oc1..c",
    "Allow dynamic-group id ocid1.dynamicgroup.oc1..d to use secrets in tenancy",
    "Allow any-group to inspect users in tenancy",
    "Allow service FaaS to use virtual-network-family in compartment Project-A:Project-A2",
    "Allow group XYZ to manage groups in tenancy where any {request.permission='GROUP_INSPECT', "
    "request.permission='GROUP_CREATE'}",
    "Allow group Contractors to manage instance-family in tenancy where request.utc-timestamp before '2022-01-01T00:00Z'",
    "Allow group SummerInterns to manage instance-family in tenancy "
    "where ANY {request.utc-timestamp.month-of-year in ('6', '7', '8')}",
    "Allow group DayShift to manage instance-family in tenancy "
    "where request.utc-timestamp.time-of-day between '17:00:00Z' and '01:00:00Z'",
    "Allow group A to manage object-family in tenancy where all {target.bucket.name=/A-*/,target.bucket.name!='A-x'}",
    "deny group SampleGroup to { BUCKET_INSPECT } in tenancy",
    "deny any-user to manage policies in tenancy where all {target.policy.type='deny', "
    "request.principal.id!='ocid1.user.oc1..u'}",
    "Define tenancy Acme as ocid1.tenancy.oc1..t",
    "Endorse group A to manage object-family in any-tenancy",
    "Admit group A of tenancy Acme to read buckets in compartment c",
]

INVALID = [
    "this is not a policy statement",
    "Allow group Administrators to manage buckets",
    "Allow group Administrators to destroy buckets in tenancy",
    "Allow group Administrators to manage buckets in tenancy extra",
    "Deny group A to manage buckets in",
    "Deny group to manage buckets in tenancy",
    "Deny someone A to manage buckets in tenancy",
    "Deny group A to manage buckets in tenancy where",
    "Deny group A to manage buckets in tenancy where all {request.region='iad'",
    "Deny group A to manage buckets in tenancy where request.region 'iad'",
    "Deny group A to { } in tenancy",
    "Deny group A to manage buckets in tenancy where " + "all {" * 200 + "a='b'" + "}" * 200,
]


def test_policy_statements_are_checked(world):
    t, _ = world
    make = lambda name, statements: t.idc.create_policy(M.CreatePolicyDetails(
        compartment_id=TENANCY, name=name, description="d", statements=statements)).data
    policy = make("valid", VALID)
    assert policy.statements == VALID
    for i, statement in enumerate(INVALID):
        for call in (lambda: make(f"bad-{i}", [VALID[0], statement]),
                     lambda: t.idc.update_policy(policy.id, M.UpdatePolicyDetails(statements=[statement]))):
            with pytest.raises(oci.exceptions.ServiceError) as e:
                call()
            assert (e.value.status, e.value.code) == (400, "InvalidParameter"), statement
    assert t.idc.get_policy(policy.id).data.statements == VALID
    assert [p.name for p in t.idc.list_policies(TENANCY).data] == ["valid"]
    t.idc.delete_policy(policy.id)
