# verifies(L2): aws/rds: DescribeEvents
# verifies(L2): aws/dax: DescribeEvents
import boto3
import pytest
import requests

from conftest import start


@pytest.fixture
def fixed():
    yield from start({"MCLE_CLOCK": "fixed:2026-01-01T10:00:00Z"})


def client(url, name):
    return boto3.client(name, endpoint_url=url, region_name="us-east-1", aws_access_key_id="test",
                        aws_secret_access_key="test")


def test_events_are_kept_for_14_days(fixed):
    rds, dax = client(fixed, "rds"), client(fixed, "dax")
    rds.create_db_parameter_group(DBParameterGroupName="old-group", DBParameterGroupFamily="postgres16",
                                  Description="d")
    rds.modify_db_parameter_group(DBParameterGroupName="old-group", Parameters=[
        {"ParameterName": "max_connections", "ParameterValue": "10", "ApplyMethod": "pending-reboot"}])
    dax.create_parameter_group(ParameterGroupName="old-dax")
    advance = lambda days: requests.post(f"{fixed}/_mcle/clock/advance", json={"ms": days * 86400 * 1000})
    stored = lambda name: f'"{name}"'.encode() in requests.get(f"{fixed}/_mcle/state/export").content
    events = lambda: ([e["SourceIdentifier"] for e in rds.describe_events(Duration=14 * 24 * 60)["Events"]],
                      [e["SourceName"] for e in dax.describe_events(Duration=14 * 24 * 60)["Events"]])
    rds.delete_db_parameter_group(DBParameterGroupName="old-group")
    dax.delete_parameter_group(ParameterGroupName="old-dax")

    advance(13)
    assert events() == (["old-group"], ["old-dax"])
    assert stored("old-group") and stored("old-dax")
    advance(2)
    assert events() == ([], [])
    assert not stored("old-group") and not stored("old-dax")
