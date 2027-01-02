# verifies(L2): aws/dsql: CreateCluster, GetCluster, UpdateCluster, DeleteCluster, ListClusters
# verifies(L2): aws/dsql: GetVpcEndpointServiceName, PutClusterPolicy, GetClusterPolicy, DeleteClusterPolicy
# verifies(L2): aws/dsql: TagResource, UntagResource, ListTagsForResource
"""Aurora DSQL cluster records over boto3."""
import json

import pytest
from botocore.exceptions import ClientError

from test_aws_iam_resources import client

POLICY = json.dumps({"Version": "2012-10-17", "Statement": []})


def code(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def test_clusters(mcle):
    dsql = client(mcle, "dsql")
    made = dsql.create_cluster(tags={"a": "1"}, clientToken="once")
    ident, arn = made["identifier"], made["arn"]
    assert made["status"] == "ACTIVE" and made["deletionProtectionEnabled"]
    assert dsql.create_cluster(clientToken="once")["identifier"] == ident
    got = dsql.get_cluster(identifier=ident)
    assert got["tags"] == {"a": "1"} and "endpoint" not in got
    assert [c["identifier"] for c in dsql.list_clusters()["clusters"]] == [ident]
    assert dsql.get_vpc_endpoint_service_name(identifier=ident)["serviceName"].startswith("com.amazonaws.us-east-1.dsql-")

    dsql.tag_resource(resourceArn=arn, tags={"b": "2"})
    dsql.untag_resource(resourceArn=arn, tagKeys=["a"])
    assert dsql.list_tags_for_resource(resourceArn=arn)["tags"] == {"b": "2"}

    assert code(dsql.get_cluster_policy, identifier=ident) == "ResourceNotFoundException"
    first = dsql.put_cluster_policy(identifier=ident, policy=POLICY)["policyVersion"]
    second = dsql.put_cluster_policy(identifier=ident, policy=POLICY, expectedPolicyVersion=first)["policyVersion"]
    assert first != second
    assert code(dsql.put_cluster_policy, identifier=ident, policy=POLICY,
                expectedPolicyVersion=first) == "ConflictException"
    assert dsql.get_cluster_policy(identifier=ident)["policyVersion"] == second
    dsql.delete_cluster_policy(identifier=ident)

    assert code(dsql.delete_cluster, identifier=ident) == "ConflictException"
    dsql.update_cluster(identifier=ident, deletionProtectionEnabled=False)
    assert dsql.delete_cluster(identifier=ident)["status"] == "DELETING"
    assert code(dsql.get_cluster, identifier=ident) == "ResourceNotFoundException"
