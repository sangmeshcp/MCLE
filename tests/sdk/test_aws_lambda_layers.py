# verifies(L2): aws/lambda: PublishLayerVersion, GetLayerVersion, GetLayerVersionByArn, DeleteLayerVersion
# verifies(L2): aws/lambda: ListLayerVersions, ListLayers
import io
import json
import shutil
import zipfile

import pytest
from botocore.exceptions import ClientError

from conftest import start
from test_aws_cloudformation import client, code

HANDLER = "import helper\ndef handler(e, c):\n    return helper.greet()\n"
ROLE = "arn:aws:iam::000000000000:role/r"


def zipped(**files):
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as z:
        for name, text in files.items():
            z.writestr(name, text)
    return buf.getvalue()


def layer(word):
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as z:
        z.writestr("python/helper.py", f"def greet():\n    return '{word}'\n")
    return buf.getvalue()


def test_layers(sandbox):
    url, sb = sandbox
    lam = client(url, "lambda", sb["access_key"])
    one = lam.publish_layer_version(LayerName="helpers", Content={"ZipFile": layer("one")},
                                    CompatibleRuntimes=["python3.12"], Description="d")
    two = lam.publish_layer_version(LayerName="helpers", Content={"ZipFile": layer("two")})
    assert (one["Version"], two["Version"]) == (1, 2)
    assert lam.get_layer_version(LayerName="helpers", VersionNumber=1)["Content"]["CodeSize"] > 0
    assert lam.get_layer_version_by_arn(Arn=two["LayerVersionArn"])["Version"] == 2
    assert [v["Version"] for v in lam.list_layer_versions(LayerName="helpers")["LayerVersions"]] == [2, 1]
    assert [v["Version"] for v in lam.list_layer_versions(
        LayerName="helpers", CompatibleRuntime="python3.12")["LayerVersions"]] == [1]
    assert lam.list_layers()["Layers"][0]["LatestMatchingVersion"]["Version"] == 2

    lam.create_function(FunctionName="f", Runtime="python3.12", Handler="app.handler", Role=ROLE,
                        Code={"ZipFile": zipped(**{"app.py": HANDLER})}, Layers=[one["LayerVersionArn"]])
    assert lam.get_function_configuration(FunctionName="f")["Layers"][0]["Arn"] == one["LayerVersionArn"]

    def call():
        return json.loads(lam.invoke(FunctionName="f")["Payload"].read())

    if shutil.which("python3"):
        assert call() == "one"
        lam.delete_layer_version(LayerName="helpers", VersionNumber=1)
        assert call() == "one"
        lam.update_function_configuration(FunctionName="f", Layers=[two["LayerVersionArn"]])
        assert call() == "two"
    with pytest.raises(ClientError) as e:
        lam.update_function_configuration(FunctionName="f", Layers=[two["LayerArn"] + ":9"])
    assert code(e) == "InvalidParameterValueException"
    lam.update_function_configuration(FunctionName="f", Layers=[])
    assert not lam.get_function_configuration(FunctionName="f").get("Layers")


@pytest.fixture(scope="module")
def enforcing():
    yield from start({"MCLE_IAM": "enforce"})


def test_iam_enforce(enforcing):
    admin = client(enforcing, "lambda")
    arn = admin.publish_layer_version(LayerName="secret", Content={"ZipFile": layer("x")})["LayerVersionArn"]
    iam = client(enforcing, "iam")
    iam.create_user(UserName="u")
    key = iam.create_access_key(UserName="u")["AccessKey"]
    iam.put_user_policy(UserName="u", PolicyName="p", PolicyDocument=json.dumps({
        "Version": "2012-10-17", "Statement": [
            {"Effect": "Allow", "Action": ["lambda:CreateFunction", "iam:PassRole"], "Resource": "*"},
            {"Effect": "Allow", "Action": "lambda:PublishLayerVersion",
             "Resource": "arn:aws:lambda:us-east-1:000000000000:layer:mine"}]}))
    lam = client(enforcing, "lambda", key["AccessKeyId"], key["SecretAccessKey"])
    lam.publish_layer_version(LayerName="mine", Content={"ZipFile": layer("y")})
    for call in (lambda: lam.publish_layer_version(LayerName="other", Content={"ZipFile": layer("y")}),
                 lambda: lam.create_function(
                     FunctionName="f", Runtime="python3.12", Handler="app.handler", Role=ROLE,
                     Code={"ZipFile": zipped(**{"app.py": HANDLER})}, Layers=[arn])):
        with pytest.raises(ClientError) as e:
            call()
        assert code(e) == "AccessDeniedException"
