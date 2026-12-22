"""Needs Docker, the testcontainers extra and MCLE_IMAGE built from this repository."""

import os

import pytest

pytest.importorskip("testcontainers")
if not os.environ.get("MCLE_IMAGE"):
    pytest.skip("set MCLE_IMAGE to an image built from this repository", allow_module_level=True)


def test_container():
    import boto3

    from mcle_testing.container import Container

    container = Container(os.environ["MCLE_IMAGE"])
    try:
        url = container.client.url
        s3 = boto3.client(
            "s3", endpoint_url=url, aws_access_key_id="test", aws_secret_access_key="test",
            region_name="us-east-1",
        )
        s3.create_bucket(Bucket="in-a-container")
        container.client.assert_no_gaps()
    finally:
        container.stop()
