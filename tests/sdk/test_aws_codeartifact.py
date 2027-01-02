# verifies(L2): aws/codeartifact: CreateDomain, DescribeDomain, ListDomains, DeleteDomain
# verifies(L2): aws/codeartifact: CreateRepository, DescribeRepository, UpdateRepository, DeleteRepository, ListRepositories, ListRepositoriesInDomain
# verifies(L2): aws/codeartifact: AssociateExternalConnection, DisassociateExternalConnection, ListPackages
# verifies(L2): aws/codeartifact: PutDomainPermissionsPolicy, GetDomainPermissionsPolicy, DeleteDomainPermissionsPolicy
# verifies(L2): aws/codeartifact: PutRepositoryPermissionsPolicy, GetRepositoryPermissionsPolicy, DeleteRepositoryPermissionsPolicy
# verifies(L2): aws/codeartifact: TagResource, UntagResource, ListTagsForResource
# verifies(L1): aws/codeartifact: GetRepositoryEndpoint, GetAuthorizationToken
import json

import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError


def client(sandbox):
    url, sb = sandbox
    return boto3.client("codeartifact", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x",
                        config=Config(retries={"max_attempts": 1}))


def code(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


POLICY = json.dumps({"Version": "2012-10-17", "Statement": []})


def test_domains_and_repositories(sandbox):
    ca = client(sandbox)
    made = ca.create_domain(domain="dom", tags=[{"key": "a", "value": "1"}])["domain"]
    assert made["arn"] == "arn:aws:codeartifact:us-east-1:000000000000:domain/dom"
    assert code(ca.create_domain, domain="dom") == "ConflictException"
    ca.create_repository(domain="dom", repository="upstream")
    repo = ca.create_repository(domain="dom", repository="app", description="d",
                                upstreams=[{"repositoryName": "upstream"}])["repository"]
    assert repo["upstreams"] == [{"repositoryName": "upstream"}]
    assert code(ca.create_repository, domain="dom", repository="xx",
                upstreams=[{"repositoryName": "none"}]) == "ResourceNotFoundException"
    assert ca.describe_domain(domain="dom")["domain"]["repositoryCount"] == 2
    assert [d["name"] for d in ca.list_domains()["domains"]] == ["dom"]
    ca.update_repository(domain="dom", repository="app", description="e")
    assert ca.describe_repository(domain="dom", repository="app")["repository"]["description"] == "e"
    assert len(ca.list_repositories()["repositories"]) == 2
    first = ca.list_repositories_in_domain(domain="dom", maxResults=1)
    assert len(ca.list_repositories_in_domain(domain="dom", nextToken=first["nextToken"])["repositories"]) == 1
    assert [r["name"] for r in ca.list_repositories(repositoryPrefix="up")["repositories"]] == ["upstream"]
    got = ca.associate_external_connection(domain="dom", repository="upstream",
                                           externalConnection="public:pypi")["repository"]
    assert got["externalConnections"][0]["packageFormat"] == "pypi"
    assert code(ca.associate_external_connection, domain="dom", repository="upstream",
                externalConnection="public:npmjs") == "ServiceQuotaExceededException"
    ca.disassociate_external_connection(domain="dom", repository="upstream", externalConnection="public:pypi")
    assert ca.list_packages(domain="dom", repository="app")["packages"] == []

    revision = ca.put_domain_permissions_policy(domain="dom", policyDocument=POLICY)["policy"]["revision"]
    assert ca.get_domain_permissions_policy(domain="dom")["policy"]["revision"] == revision
    assert code(ca.put_domain_permissions_policy, domain="dom", policyDocument=POLICY,
                policyRevision="old") == "ConflictException"
    ca.delete_domain_permissions_policy(domain="dom")
    assert code(ca.get_domain_permissions_policy, domain="dom") == "ResourceNotFoundException"
    ca.put_repository_permissions_policy(domain="dom", repository="app", policyDocument=POLICY)
    assert ca.get_repository_permissions_policy(domain="dom", repository="app")["policy"]["document"] == POLICY
    ca.delete_repository_permissions_policy(domain="dom", repository="app")

    for call, extra in ((ca.get_repository_endpoint, {"repository": "app", "format": "pypi"}),
                        (ca.get_authorization_token, {})):
        with pytest.raises(ClientError) as e:
            call(domain="dom", **extra)
        assert "no package endpoints" in e.value.response["Error"]["Message"]
    arn = repo["arn"]
    ca.tag_resource(resourceArn=arn, tags=[{"key": "b", "value": "2"}])
    assert ca.list_tags_for_resource(resourceArn=arn)["tags"] == [{"key": "b", "value": "2"}]
    ca.untag_resource(resourceArn=arn, tagKeys=["b"])
    assert ca.list_tags_for_resource(resourceArn=arn)["tags"] == []
    assert code(ca.delete_domain, domain="dom") == "ConflictException"
    ca.delete_repository(domain="dom", repository="upstream")
    assert ca.describe_repository(domain="dom", repository="app")["repository"]["upstreams"] == []
    ca.delete_repository(domain="dom", repository="app")
    assert ca.delete_domain(domain="dom")["domain"]["status"] == "Deleted"
