# verifies(L2): aws/route53: ListTagsForResources
import uuid

from test_aws_apigatewayv2 import client, code


def test_list_tags_for_resources(mcle):
    r53 = client(mcle, "route53")
    zones = [r53.create_hosted_zone(Name=f"t-{uuid.uuid4().hex[:6]}.example.com", CallerReference=uuid.uuid4().hex)["HostedZone"]["Id"].split("/")[-1] for _ in range(2)]
    r53.change_tags_for_resource(ResourceType="hostedzone", ResourceId=zones[0], AddTags=[{"Key": "a", "Value": "1"}])
    sets = r53.list_tags_for_resources(ResourceType="hostedzone", ResourceIds=zones)["ResourceTagSets"]
    assert [s["ResourceId"] for s in sets] == zones
    assert sets[0]["Tags"] == [{"Key": "a", "Value": "1"}] and sets[1]["Tags"] == []
    assert code(lambda: r53.list_tags_for_resources(ResourceType="hostedzone", ResourceIds=["ZNOPE"])) == "NoSuchHostedZone"
    for z in zones:
        r53.delete_hosted_zone(Id=z)
