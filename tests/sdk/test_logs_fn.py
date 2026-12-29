"""`mcle logs fn` prints what a function wrote."""
import io
import os
import subprocess
import zipfile

import boto3

from conftest import _binary


def test_logs_fn(sandbox):
    url, sb = sandbox
    lam = boto3.client("lambda", endpoint_url=url, region_name="us-east-1", aws_access_key_id=sb["access_key"],
                       aws_secret_access_key="x")
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as z:
        z.writestr("app.py", "def handler(e, c):\n    print('hello from', e['n'])\n    return 1\n")
    lam.create_function(FunctionName="chatty", Runtime="python3.12", Role="arn:aws:iam::000000000000:role/fn",
                        Handler="app.handler", Code={"ZipFile": buf.getvalue()})
    lam.invoke(FunctionName="chatty", Payload=b'{"n": 1}')
    lam.invoke(FunctionName="chatty", Payload=b'{"n": 2}')

    def logs(*args):
        return subprocess.run([_binary(), "logs", "fn", *args, "--url", url, "--sandbox", sb["id"]],
                              capture_output=True, text=True, check=True, env={**os.environ, "NO_PROXY": "*"})

    out = logs("chatty").stdout
    assert "hello from 1" in out and out.index("hello from 1") < out.index("hello from 2")
    assert out.count("== ") == 2
    assert "no calls of `quiet`" in logs("quiet").stderr
