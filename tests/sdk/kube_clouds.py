"""What the Kubernetes tests share: each cloud's official control-plane client, and bearer tokens
made the way each cloud's own command line makes them."""
import base64
import uuid

import boto3
import requests

ACCOUNT, REGION = "000000000000", "us-east-1"
AKS_RG, AKS_SUB = "rg-k8s", "00000000-0000-0000-0000-000000000000"
CE_HOST = "containers.cloud.ibm.com"


def eks_client(url, service="eks", **creds):
    creds = creds or {"aws_access_key_id": "test", "aws_secret_access_key": "test"}
    return boto3.client(service, endpoint_url=url, region_name=REGION, **creds)


def eks_create(url, name):
    return eks_client(url).create_cluster(
        name=name, roleArn=f"arn:aws:iam::{ACCOUNT}:role/eks",
        resourcesVpcConfig={"subnetIds": []})["cluster"]


def eks_token(url, name, **creds):
    """As `aws eks get-token`: a presigned GetCallerIdentity URL that signs the cluster name."""
    sts = eks_client(url, "sts", **creds)

    def take(params, context, **_):
        context["cluster"] = params.pop("ClusterName")

    def sign(request, **_):
        request.headers["x-k8s-aws-id"] = request.context["cluster"]

    sts.meta.events.register("provide-client-params.sts.GetCallerIdentity", take)
    sts.meta.events.register("before-sign.sts.GetCallerIdentity", sign)
    signed = sts.generate_presigned_url("get_caller_identity", Params={"ClusterName": name},
                                        ExpiresIn=60, HttpMethod="GET")
    return "k8s-aws-v1." + base64.urlsafe_b64encode(signed.encode()).decode().rstrip("=")


class _Bearer:
    def __new__(cls, token="e30.eyJvaWQiOiJ0ZXN0In0."):
        from azure.core.pipeline.policies import SansIOHTTPPolicy

        class Policy(SansIOHTTPPolicy):
            def on_request(self, request):
                request.http_request.headers["Authorization"] = f"Bearer {token}"

        return Policy()


class _Unused:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


def aks_client(url):
    from azure.mgmt.containerservice import ContainerServiceClient
    from azure.mgmt.resource.resources import ResourceManagementClient

    kw = dict(base_url=url, authentication_policy=_Bearer())
    ResourceManagementClient(_Unused(), AKS_SUB, **kw).resource_groups.create_or_update(AKS_RG, {"location": "eastus"})
    return ContainerServiceClient(_Unused(), AKS_SUB, polling_interval=1, **kw)


def aks_create(client, name):
    return client.managed_clusters.begin_create_or_update(AKS_RG, name, {
        "location": "eastus", "identity": {"type": "SystemAssigned"}, "dns_prefix": name,
        "agent_pool_profiles": [{"name": "system", "mode": "System", "count": 1, "vm_size": "Standard_B2s"}]},
        polling_interval=1)


def gke_client(url, token=None):
    """Through the path prefix: operation paths alone are shared with other Google services."""
    from google.api_core.client_options import ClientOptions
    from google.auth.credentials import AnonymousCredentials
    from google.cloud import container_v1
    from google.oauth2.credentials import Credentials

    credentials = Credentials(token) if token else AnonymousCredentials()
    return container_v1.ClusterManagerClient(
        transport="rest", credentials=credentials, client_options=ClientOptions(api_endpoint=f"{url}/_gcp/container"))


def gke_create(client, where, name):
    return client.create_cluster(request={"parent": where, "cluster": {"name": name, "initial_node_count": 1}})


def oke_clients(url, tmp_path, signed=None):
    """`(container engine, network, signer)` of the administrator or of `signed`."""
    import oci
    from test_oci_iam import signer

    cfg, key = signed or signer(tmp_path, "ocid1.user.oc1..admin")
    return (oci.container_engine.ContainerEngineClient(cfg, signer=key, service_endpoint=url),
            oci.core.VirtualNetworkClient(cfg, signer=key, service_endpoint=url), key)


def oke_create(url, tmp_path, name, compartment=None):
    """Returns `(client, cluster id, work request id, compartment)`."""
    import oci

    compartment = compartment or "ocid1.compartment.oc1.." + uuid.uuid4().hex[:8]
    ce, net, _ = oke_clients(url, tmp_path)
    vcn = net.create_vcn(oci.core.models.CreateVcnDetails(compartment_id=compartment, cidr_block="10.0.0.0/16")).data
    made = ce.create_cluster(oci.container_engine.models.CreateClusterDetails(
        name=name, compartment_id=compartment, vcn_id=vcn.id,
        kubernetes_version=ce.get_cluster_options("all").data.kubernetes_versions[-1]))
    work = made.headers["opc-work-request-id"]
    return ce, ce.get_work_request(work).data.resources[0].identifier, work, compartment


def oke_token(cluster, signed_with):
    """As `oci ce cluster generate-token`: the signature and date of a request, in its query."""
    url = f"https://containerengine.us-ashburn-1.oraclecloud.com/cluster_request/{cluster}"
    request = signed_with(requests.Request("GET", url).prepare())
    query = {"authorization": request.headers["authorization"], "date": request.headers["date"]}
    token_url = requests.Request("GET", url, params=query).prepare().url
    return base64.urlsafe_b64encode(token_url.encode()).decode()


def ibm_bearer(url, key="admin-key"):
    r = requests.post(f"{url}/identity/token", data={
        "grant_type": "urn:ibm:params:oauth:grant-type:apikey", "apikey": key})
    assert r.status_code == 200, r.text
    return {"authorization": f"Bearer {r.json()['access_token']}"}


def iks(url, method, path, headers, **kw):
    """IBM publishes no Python client for Kubernetes Service; this is its Go client's request."""
    return requests.request(method, f"{url}/global{path}", headers={**headers, "Host": CE_HOST}, **kw)


def iks_network(url, headers, name):
    """A VPC and one subnet for a cluster, which cannot be made without them."""
    def post(path, body):
        r = requests.post(f"{url}/v1/{path}?version=2024-01-01&generation=2", json=body,
                          headers={**headers, "Host": "us-south.iaas.cloud.ibm.com"})
        assert r.status_code == 201, r.text
        return r.json()["id"]

    name = f"net-{name}-{uuid.uuid4().hex[:6]}".lower()
    vpc = post("vpcs", {"name": name})
    subnet = post("subnets", {"name": name, "vpc": {"id": vpc}, "zone": {"name": "us-south-1"},
                              "total_ipv4_address_count": 16})
    return vpc, [{"id": "us-south-1", "subnetID": subnet}]


def iks_create(url, headers, name):
    vpc, zones = iks_network(url, headers, name)
    r = iks(url, "POST", "/v2/vpc/createCluster", headers, json={
        "name": name, "provider": "vpc-gen2",
        "workerPool": {"workerCount": 1, "flavor": "bx2.4x16", "vpcID": vpc, "zones": zones}})
    assert r.status_code == 201, r.text
    return r.json()["clusterID"]


def iks_cluster(url, headers, named):
    r = iks(url, "GET", f"/v2/getCluster?cluster={named}", headers)
    assert r.status_code == 200, r.text
    return r.json()


def iks_kubeconfig(url, headers, named, admin=True, format="yaml"):
    return iks(url, "POST", "/v2/applyRBACAndGetKubeconfig", headers,
               json={"cluster": named, "admin": admin, "format": format})
