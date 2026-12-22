"""Object -> Code Engine function -> object, against MCLE.

There is no queue step: MCLE has no IBM Cloud queue service whose messages a consumer can
receive.

Run: mcle run --strict=L2 -- python main.py
"""

import base64
import os
from urllib.parse import urlparse

import ibm_boto3
import requests
from ibm_botocore.client import Config
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_code_engine_sdk.code_engine_v2 import CodeEngineV2
from ibm_platform_services import ResourceControllerV2

SOURCE = """
def main(params):
    return {"result": params["text"].upper()}
"""

COS = "http://s3.us-south.cloud-object-storage.appdomain.cloud"


def main():
    endpoint = os.environ["MCLE_ENDPOINT"]
    authenticator = IAMAuthenticator(os.environ["IBMCLOUD_API_KEY"], url=endpoint)

    resources = ResourceControllerV2(authenticator=authenticator)
    resources.set_service_url(endpoint)
    instance = resources.create_resource_instance(
        name="cos", resource_group="default", resource_plan_id="standard",
        target="crn:v1:bluemix:public:globalcatalog::::deployment:cloud-object-storage-standard-global",
    ).get_result()["id"]

    # The client keeps the Cloud Object Storage host name; MCLE is its HTTP proxy.
    cos = ibm_boto3.client("s3", endpoint_url=COS, aws_access_key_id="hmac", aws_secret_access_key="mcle",
                           config=Config(proxies={"http": endpoint}, signature_version="s3v4"))
    cos.meta.events.register(
        "before-call.s3.CreateBucket",
        lambda params, **_: params["headers"].__setitem__("ibm-service-instance-id", instance))
    cos.create_bucket(Bucket="mcle-demo")
    cos.put_object(Bucket="mcle-demo", Key="input.txt", Body=b"hello")

    code = CodeEngineV2(authenticator=authenticator)
    code.set_service_url(f"{endpoint}/v2")
    code.set_default_headers({"Host": "api.us-south.codeengine.cloud.ibm.com"})
    project = code.create_project(name="demo").get_result()["id"]
    function = code.create_function(
        project_id=project, name="shout", runtime="python-3.11",
        code_reference="data:text/plain;base64," + base64.b64encode(SOURCE.encode()).decode(),
    ).get_result()

    text = cos.get_object(Bucket="mcle-demo", Key="input.txt")["Body"].read().decode()
    response = requests.post(endpoint, json={"text": text}, timeout=30,
                             headers={"Host": urlparse(function["endpoint"]).hostname})
    response.raise_for_status()
    cos.put_object(Bucket="mcle-demo", Key="result.txt", Body=response.json()["result"].encode())

    result = cos.get_object(Bucket="mcle-demo", Key="result.txt")["Body"].read()
    assert result == b"HELLO", result
    print("ibm/python: OK")


if __name__ == "__main__":
    main()
