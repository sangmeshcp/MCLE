"""The older Elasticsearch Service API with boto3, over the OpenSearch Service domains."""

from aws_catalogue import client, code


def test_elasticsearch_api(mcle):
    # verifies(L2): aws/opensearch: CreateElasticsearchDomain, DescribeElasticsearchDomain, DescribeElasticsearchDomains, DescribeElasticsearchDomainConfig
    # verifies(L2): aws/opensearch: UpdateElasticsearchDomainConfig, DeleteElasticsearchDomain
    # verifies(L2): aws/opensearch: ListElasticsearchVersions, GetCompatibleElasticsearchVersions
    es = client(mcle, "es", region="ap-south-1")
    made = es.create_elasticsearch_domain(
        DomainName="logs", ElasticsearchVersion="7.9",
        ElasticsearchClusterConfig={"InstanceType": "r5.large.elasticsearch", "InstanceCount": 2},
        TagList=[{"Key": "a", "Value": "1"}])["DomainStatus"]
    assert made["ElasticsearchVersion"] == "7.9"
    assert made["ElasticsearchClusterConfig"]["InstanceType"] == "r5.large.elasticsearch"
    assert code(es.create_elasticsearch_domain, DomainName="logs") == "ResourceAlreadyExistsException"
    assert code(es.create_elasticsearch_domain, DomainName="other",
                AutoTuneOptions={"DesiredState": "ENABLED"}) == "ValidationException"

    domain = es.describe_elasticsearch_domain(DomainName="logs")["DomainStatus"]
    assert domain["Endpoint"] and domain["ARN"] == made["ARN"]
    assert es.describe_elasticsearch_domains(DomainNames=["logs"])["DomainStatusList"]
    # The newer API sees the same domain.
    newer = client(mcle, "opensearch", region="ap-south-1").describe_domain(DomainName="logs")["DomainStatus"]
    assert newer["EngineVersion"] == "Elasticsearch_7.9"
    assert newer["ClusterConfig"]["InstanceType"] == "r5.large.search"

    es.update_elasticsearch_domain_config(DomainName="logs", ElasticsearchClusterConfig={"InstanceCount": 3})
    conf = es.describe_elasticsearch_domain_config(DomainName="logs")["DomainConfig"]
    assert conf["ElasticsearchClusterConfig"]["Options"]["InstanceCount"] == 3
    assert conf["ElasticsearchVersion"]["Options"] == "7.9"

    assert es.list_domain_names()["DomainNames"][0]["DomainName"] == "logs"
    es.add_tags(ARN=made["ARN"], TagList=[{"Key": "b", "Value": "2"}])
    es.remove_tags(ARN=made["ARN"], TagKeys=["a"])
    assert es.list_tags(ARN=made["ARN"])["TagList"] == [{"Key": "b", "Value": "2"}]
    assert "7.10" in es.list_elasticsearch_versions()["ElasticsearchVersions"]
    compatible = es.get_compatible_elasticsearch_versions(DomainName="logs")["CompatibleElasticsearchVersions"]
    assert compatible[0]["SourceVersion"] == "7.9" and "7.10" in compatible[0]["TargetVersions"]

    assert es.delete_elasticsearch_domain(DomainName="logs")["DomainStatus"]["Deleted"]
    assert code(es.describe_elasticsearch_domain, DomainName="logs") == "ResourceNotFoundException"
