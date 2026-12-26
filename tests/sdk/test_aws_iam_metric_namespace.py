# verifies(L2): aws/cloudwatch: PutMetricData
"""`cloudwatch:namespace`, the condition key that scopes PutMetricData in a policy."""
from test_aws_iam_resources import allowed, client, url, user  # noqa: F401


def test_put_metric_data_is_scoped_by_namespace(url):
    def may(effect, namespace, sent):
        statement = {"Effect": effect, "Action": "cloudwatch:PutMetricData", "Resource": "*",
                     "Condition": {"StringEquals": {"cloudwatch:namespace": namespace}}}
        extra = [statement]
        if effect == "Deny":
            extra.append({"Effect": "Allow", "Action": "cloudwatch:PutMetricData", "Resource": "*"})
        creds = user(url, "logs:DescribeLogGroups", "*", extra=extra)
        cloudwatch = client(url, "cloudwatch", **creds)
        return allowed(lambda: cloudwatch.put_metric_data(
            Namespace=sent, MetricData=[{"MetricName": "n", "Value": 1}]))

    assert may("Allow", "app", "app")
    assert not may("Allow", "app", "other")
    assert not may("Deny", "secret", "secret")
    assert may("Deny", "secret", "app")
