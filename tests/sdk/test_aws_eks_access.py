# verifies(L2): aws/eks: CreateAddon, DescribeAddon, UpdateAddon, DeleteAddon, ListAddons, DescribeAddonVersions
# verifies(L2): aws/eks: CreateAccessEntry, DescribeAccessEntry, UpdateAccessEntry, DeleteAccessEntry, ListAccessEntries
# verifies(L2): aws/eks: AssociateAccessPolicy, DisassociateAccessPolicy, ListAssociatedAccessPolicies, ListAccessPolicies
# verifies(L2): aws/eks: CreatePodIdentityAssociation, DescribePodIdentityAssociation, UpdatePodIdentityAssociation, DeletePodIdentityAssociation, ListPodIdentityAssociations
import boto3
import pytest
from botocore.exceptions import ClientError

ROLE = "arn:aws:iam::000000000000:role/eks-cluster"
ADMIN = "arn:aws:eks::aws:cluster-access-policy/AmazonEKSAdminPolicy"
VIEW = "arn:aws:eks::aws:cluster-access-policy/AmazonEKSViewPolicy"


@pytest.fixture
def eks(sandbox):
    url, sb = sandbox
    client = boto3.client("eks", endpoint_url=url, region_name="us-east-1",
                          aws_access_key_id=sb["access_key"], aws_secret_access_key="x")
    client.create_cluster(name="c1", roleArn=ROLE, resourcesVpcConfig={"subnetIds": ["subnet-1"]},
                          accessConfig={"authenticationMode": "API_AND_CONFIG_MAP"})
    return client


def code(call, **kw):
    with pytest.raises(ClientError) as e:
        call(**kw)
    return e.value.response["Error"]["Code"]


def test_addons(eks):
    versions = eks.describe_addon_versions(addonName="vpc-cni")["addons"]
    assert versions and versions[0]["addonName"] == "vpc-cni" and versions[0]["addonVersions"]
    a = eks.create_addon(clusterName="c1", addonName="vpc-cni", addonVersion="v1.19.2-eksbuild.1",
                         tags={"env": "t"})["addon"]
    assert a["addonName"] == "vpc-cni" and a["status"] == "ACTIVE" and a["addonVersion"] == "v1.19.2-eksbuild.1"
    assert code(eks.create_addon, clusterName="c1", addonName="vpc-cni") == "ResourceInUseException"
    eks.create_addon(clusterName="c1", addonName="coredns")
    assert sorted(eks.list_addons(clusterName="c1")["addons"]) == ["coredns", "vpc-cni"]
    u = eks.update_addon(clusterName="c1", addonName="vpc-cni", addonVersion="v1.20.0-eksbuild.1")["update"]
    assert u["type"] == "AddonUpdate"
    assert eks.describe_addon(clusterName="c1", addonName="vpc-cni")["addon"]["addonVersion"] == "v1.20.0-eksbuild.1"
    assert eks.list_updates(name="c1", addonName="vpc-cni")["updateIds"] == [u["id"]]
    assert eks.delete_addon(clusterName="c1", addonName="coredns")["addon"]["status"] == "DELETING"
    assert code(eks.describe_addon, clusterName="c1", addonName="coredns") == "ResourceNotFoundException"
    assert eks.list_addons(clusterName="c1")["addons"] == ["vpc-cni"]


def test_access_entries_and_policies(eks):
    arn = "arn:aws:iam::000000000000:role/dev"
    assert any(p["arn"] == ADMIN for p in eks.list_access_policies()["accessPolicies"])
    e = eks.create_access_entry(clusterName="c1", principalArn=arn, kubernetesGroups=["devs"])["accessEntry"]
    assert e["principalArn"] == arn and e["kubernetesGroups"] == ["devs"] and e["type"] == "STANDARD"
    assert code(eks.create_access_entry, clusterName="c1", principalArn=arn) == "ResourceInUseException"
    assert eks.list_access_entries(clusterName="c1")["accessEntries"] == [arn]
    got = eks.update_access_entry(clusterName="c1", principalArn=arn, kubernetesGroups=["ops"])["accessEntry"]
    assert got["kubernetesGroups"] == ["ops"]
    assert eks.describe_access_entry(clusterName="c1", principalArn=arn)["accessEntry"]["kubernetesGroups"] == ["ops"]

    eks.associate_access_policy(clusterName="c1", principalArn=arn, policyArn=ADMIN, accessScope={"type": "cluster"})
    r = eks.associate_access_policy(clusterName="c1", principalArn=arn, policyArn=VIEW,
                                    accessScope={"type": "namespace", "namespaces": ["default"]})
    assert r["associatedAccessPolicy"]["accessScope"]["namespaces"] == ["default"]
    listed = eks.list_associated_access_policies(clusterName="c1", principalArn=arn)["associatedAccessPolicies"]
    assert sorted(p["policyArn"] for p in listed) == sorted([ADMIN, VIEW])
    eks.disassociate_access_policy(clusterName="c1", principalArn=arn, policyArn=ADMIN)
    left = eks.list_associated_access_policies(clusterName="c1", principalArn=arn)["associatedAccessPolicies"]
    assert [p["policyArn"] for p in left] == [VIEW]
    assert code(eks.disassociate_access_policy, clusterName="c1", principalArn=arn, policyArn=ADMIN) == "ResourceNotFoundException"

    eks.delete_access_entry(clusterName="c1", principalArn=arn)
    assert code(eks.describe_access_entry, clusterName="c1", principalArn=arn) == "ResourceNotFoundException"
    assert eks.list_access_entries(clusterName="c1")["accessEntries"] == []


def test_pod_identity_associations(eks):
    a = eks.create_pod_identity_association(clusterName="c1", namespace="default", serviceAccount="app",
                                            roleArn=ROLE)["association"]
    assert a["associationId"].startswith("a-") and a["namespace"] == "default" and a["roleArn"] == ROLE
    assert code(eks.create_pod_identity_association, clusterName="c1", namespace="default",
                serviceAccount="app", roleArn=ROLE) == "ResourceInUseException"
    eks.create_pod_identity_association(clusterName="c1", namespace="kube", serviceAccount="dns", roleArn=ROLE)
    assert len(eks.list_pod_identity_associations(clusterName="c1")["associations"]) == 2
    only = eks.list_pod_identity_associations(clusterName="c1", namespace="kube")["associations"]
    assert [x["serviceAccount"] for x in only] == ["dns"]
    new_role = "arn:aws:iam::000000000000:role/other"
    u = eks.update_pod_identity_association(clusterName="c1", associationId=a["associationId"], roleArn=new_role)["association"]
    assert u["roleArn"] == new_role
    d = eks.describe_pod_identity_association(clusterName="c1", associationId=a["associationId"])["association"]
    assert d["roleArn"] == new_role and d["serviceAccount"] == "app"
    eks.delete_pod_identity_association(clusterName="c1", associationId=a["associationId"])
    assert code(eks.describe_pod_identity_association, clusterName="c1",
                associationId=a["associationId"]) == "ResourceNotFoundException"
