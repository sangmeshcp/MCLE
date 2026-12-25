# verifies(L2): aws/eks: DescribeCluster
# verifies(L2): azure/containerservice: ManagedClusters_ListClusterAdminCredentials
# verifies(L2): gcp/container: projects.locations.clusters.get
# verifies(L2): oci/containerengine: CreateKubeconfig
# verifies(L1): ibm/containers: get_kubeconfig
"""IAM on the Kubernetes credential operations and tokens under enforce: a grant on one cluster
allows it, its sibling is denied, and an explicit deny wins."""
import json
import uuid

import pytest
import requests
from azure.core.exceptions import HttpResponseError
from botocore.exceptions import ClientError

from compute_fake import emulator, linux, until
from kube_clouds import (ACCOUNT, AKS_RG, AKS_SUB, REGION, aks_client, aks_create, eks_client, eks_create, eks_token,
                         gke_client, gke_create, ibm_bearer, iks_cluster, iks_create, iks_kubeconfig, oke_clients,
                         oke_create, oke_token)
from test_kubernetes import ON, review, where

pytestmark = linux


def enforce(url, mode="enforce"):
    requests.post(f"{url}/_mcle/iam/mode", json={"mode": mode}).raise_for_status()


def cluster_started(e, n):
    """The token review address is known once the `n`th cluster's container runs."""
    until(lambda: len([c for c in e.commands("run ") if "k3s" in c]) >= n, "the containers")


def test_eks(tmp_path):
    for e in emulator(tmp_path, {**ON, "MCLE_IAM": "enforce"}):
        for name in ("mine", "other"):
            eks_create(e.url, name)
            until(lambda: eks_client(e.url).describe_cluster(name=name)["cluster"]["status"] == "ACTIVE", name)

        def user(*statements):
            iam, who = eks_client(e.url, "iam"), f"u{uuid.uuid4().hex[:12]}"
            iam.create_user(UserName=who)
            iam.put_user_policy(UserName=who, PolicyName="p", PolicyDocument=json.dumps(
                {"Version": "2012-10-17", "Statement": list(statements)}))
            key = iam.create_access_key(UserName=who)["AccessKey"]
            return {"aws_access_key_id": key["AccessKeyId"], "aws_secret_access_key": key["SecretAccessKey"]}

        def statement(effect, name):
            return {"Effect": effect, "Action": "eks:DescribeCluster",
                    "Resource": f"arn:aws:eks:{REGION}:{ACCOUNT}:cluster/{name}"}

        def describe(creds, name):
            try:
                eks_client(e.url, **creds).describe_cluster(name=name)
            except ClientError as err:
                return err.response["Error"]["Code"]
            return "ok"

        mine = user(statement("Allow", "mine"))
        denied = user(statement("Allow", "*"), statement("Deny", "mine"))
        assert describe(mine, "mine") == "ok" and describe(mine, "other") == "AccessDeniedException"
        assert describe(denied, "other") == "ok" and describe(denied, "mine") == "AccessDeniedException"

        # The first run is "mine", the second "other".
        assert review(e, eks_token(e.url, "mine", **mine), 0) == ["system:masters"]
        assert review(e, eks_token(e.url, "other", **mine), 1) is None
        assert review(e, eks_token(e.url, "mine", **denied), 0) is None
        assert review(e, eks_token(e.url, "other", **denied), 0) is None, "a token for another cluster"


def test_aks(tmp_path, monkeypatch):
    from test_azure_rbac import clients, oid

    for e in emulator(tmp_path, ON):
        url = e.url
        aks = aks_client(url)
        for name in ("mine", "other"):
            aks_create(aks, name).result()
        bundle = tmp_path / "ca.pem"
        bundle.write_bytes(requests.get(f"{url}/_mcle/ca.pem").content)
        https = url.replace("http://", "https://")
        _, auth, _ = clients(https, monkeypatch, str(bundle), "admin-app")
        cred, _, _ = clients(https, monkeypatch, str(bundle), f"app-{uuid.uuid4().hex}")
        scope = f"/subscriptions/{AKS_SUB}/resourceGroups/{AKS_RG}/providers/Microsoft.ContainerService/managedClusters"
        role = str(uuid.uuid4())
        auth.role_definitions.create_or_update(f"/subscriptions/{AKS_SUB}", role, {
            "role_name": f"r{role[:8]}", "assignable_scopes": [f"/subscriptions/{AKS_SUB}"],
            "permissions": [{"actions": ["Microsoft.ContainerService/managedClusters/*"]}]})
        auth.role_assignments.create(f"{scope}/mine", str(uuid.uuid4()), {
            "role_definition_id": f"/subscriptions/{AKS_SUB}/providers/Microsoft.Authorization/roleDefinitions/{role}",
            "principal_id": oid(cred)})
        token = cred.get_token("https://management.azure.com/.default").token

        def credentials(name):
            return requests.post(f"{url}{scope}/{name}/listClusterAdminCredential?api-version=2025-05-01",
                                 headers={"Authorization": f"Bearer {token}"}).status_code

        enforce(url)
        assert credentials("mine") == 200 and credentials("other") == 403
        enforce(url, "audit")
        deny = requests.put(f"{url}/subscriptions/{AKS_SUB}/resourceGroups/{AKS_RG}/providers/"
                            f"Microsoft.Authorization/denyAssignments/{uuid.uuid4()}",
                            headers={"Authorization": "Bearer e30.eyJvaWQiOiJ0ZXN0In0."},
                            json={"properties": {
                                "denyAssignmentName": "no-credentials", "permissions": [{"actions": [
                                    "Microsoft.ContainerService/managedClusters/listClusterAdminCredential/action"]}],
                                "principals": [{"id": "00000000-0000-0000-0000-000000000000",
                                                "type": "SystemDefined"}]}})
        assert deny.status_code < 300, deny.text
        enforce(url)
        assert credentials("mine") == 403
        with pytest.raises(HttpResponseError):
            aks_client(url).managed_clusters.list_cluster_admin_credentials(AKS_RG, "mine")
        enforce(url, "audit")


def test_gke(tmp_path):
    from google.api_core import exceptions as ex
    from google.cloud import iam_v2, resourcemanager_v3
    from google.iam.v1 import policy_pb2
    from google.type import expr_pb2
    from test_gcp_iam_limits import opts, token

    for e in emulator(tmp_path, ON):
        url, at = e.url, where()
        project = at.split("/")[1]
        admin = gke_client(url)
        for name in ("mine", "other"):
            gke_create(admin, at, name)
            until(lambda: admin.get_cluster(request={"name": f"{at}/clusters/{name}"}).status.name == "RUNNING", name)
        who = f"reader@{project}.iam.gserviceaccount.com"
        crm = resourcemanager_v3.ProjectsClient(**opts(url))
        policy = crm.get_iam_policy(request={"resource": f"projects/{project}",
                                             "options": {"requested_policy_version": 3}})
        policy.version = 3
        policy.bindings.append(policy_pb2.Binding(
            role="roles/container.viewer", members=[f"serviceAccount:{who}"],
            condition=expr_pb2.Expr(title="mine", expression=f"resource.name == '{at}/clusters/mine'")))
        crm.set_iam_policy(request={"resource": f"projects/{project}", "policy": policy})
        access = token(url, who)
        reader = gke_client(url, access)

        def get(name):
            reader.get_cluster(request={"name": f"{at}/clusters/{name}"})

        enforce(url)
        get("mine")
        with pytest.raises(ex.Forbidden):
            get("other")
        assert review(e, access, 0) == ["system:masters"]
        assert review(e, access, 1) is None
        enforce(url, "audit")

        iam_v2.PoliciesClient(**opts(url)).create_policy(request={
            "parent": f"policies/cloudresourcemanager.googleapis.com%2Fprojects%2F{project}/denypolicies",
            "policy_id": "no-gets", "policy": {"rules": [{"deny_rule": iam_v2.DenyRule(
                denied_principals=[f"principal://iam.googleapis.com/projects/-/serviceAccounts/{who}"],
                denied_permissions=["container.googleapis.com/clusters.get"])}]}}).result()
        enforce(url)
        with pytest.raises(ex.Forbidden):
            get("mine")
        assert review(e, access, 0) is None
        enforce(url, "audit")


def test_oke(tmp_path):
    import oci
    from test_oci_iam_compartments import TENANCY, Tenant

    for e in emulator(tmp_path, ON):
        t = Tenant(e.url, tmp_path)
        app, other = t.compartment(TENANCY, "app"), t.compartment(TENANCY, "other")
        _, mine, _, _ = oke_create(e.url, tmp_path, "mine", app)
        cluster_started(e, 1)
        _, theirs, _, _ = oke_create(e.url, tmp_path, "theirs", other)
        cluster_started(e, 2)
        admin = oke_clients(e.url, tmp_path)[0]
        for cid in (mine, theirs):
            until(lambda: admin.get_cluster(cid).data.lifecycle_state == "ACTIVE", "the cluster")
        who = t.principal("devs", "Allow group {group} to use clusters in compartment app")
        held = t.principal("held", "Allow group {group} to use clusters in compartment app",
                           "Deny group {group} to {{ CLUSTER_USE }} in compartment app")
        enforce(e.url)

        def kubeconfig(signed, cid):
            try:
                oke_clients(e.url, tmp_path, signed)[0].create_kubeconfig(cid)
            except oci.exceptions.ServiceError as err:
                return err.status
            return 200

        assert kubeconfig(who, mine) == 200 and kubeconfig(who, theirs) == 404
        assert kubeconfig(held, mine) == 404
        assert review(e, oke_token(mine, who[1]), 0) == ["system:masters"]
        assert review(e, oke_token(theirs, who[1]), 1) is None
        enforce(e.url, "audit")


def test_iks(tmp_path):
    from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
    from ibm_platform_services.context_based_restrictions_v1 import ContextBasedRestrictionsV1
    from test_ibm_iam_resources import ACCOUNT as IBM_ACCOUNT
    from test_ibm_iam_resources import World

    for e in emulator(tmp_path, ON):
        url = e.url
        w = World(url)
        a = iks_create(url, w.admin, "mine")
        cluster_started(e, 1)
        b = iks_create(url, w.admin, "other")
        cluster_started(e, 2)
        for cid in (a, b):
            until(lambda: iks_cluster(url, w.admin, cid)["state"] == "normal", "the cluster")
        w.policy({"serviceName": "containers-kubernetes", "serviceInstance": a}, role="Administrator")
        enforce(url)

        def status(named):
            return iks_kubeconfig(url, w.user, named, admin=False).status_code

        # A cluster is judged by its id however the request names it.
        assert status(a) == 200 and status("mine") == 200
        assert status(b) == 403 and status("other") == 403
        token = w.user["authorization"].split()[1]
        assert review(e, token, 0) == ["system:masters"]
        assert review(e, token, 1) is None

        enforce(url, "audit")
        cbr = ContextBasedRestrictionsV1(authenticator=IAMAuthenticator("admin-key", url=url))
        cbr.set_service_url(url)
        zone = cbr.create_zone(name="nowhere", account_id=IBM_ACCOUNT,
                               addresses=[{"type": "ipAddress", "value": "203.0.113.99"}]).get_result()
        cbr.create_rule(contexts=[{"attributes": [{"name": "networkZoneId", "value": zone["id"]}]}],
                        resources=[{"attributes": [{"name": "accountId", "value": IBM_ACCOUNT},
                                                   {"name": "serviceName", "value": "containers-kubernetes"},
                                                   {"name": "serviceInstance", "value": a}]}],
                        enforcement_mode="enabled")
        enforce(url)
        assert status("mine") == 403, "the context-based restriction did not apply"
        assert review(e, token, 0) is None
        enforce(url, "audit")
