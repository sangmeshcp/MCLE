"""`mcle run --functions MODE`."""
import os
import subprocess
import sys

from conftest import _binary

INVOKE = """
import io, zipfile, boto3
buf = io.BytesIO()
with zipfile.ZipFile(buf, "w") as z:
    z.writestr("app.py", "def handler(e, c):\\n    return 'ran'\\n")
lam = boto3.client("lambda", region_name="us-east-1")
lam.create_function(FunctionName="f", Runtime="python3.12", Role="arn:aws:iam::000000000000:role/fn",
                    Handler="app.handler", Code={"ZipFile": buf.getvalue()})
print(lam.invoke(FunctionName="f")["Payload"].read().decode())
"""


def run(mode, env=None):
    return subprocess.run([_binary(), "run", "--port", "0", "--kafka-port", "0", "--functions", mode, "--",
                           sys.executable, "-c", INVOKE], capture_output=True, text=True,
                          env={**os.environ, **(env or {})}, timeout=60)


def test_run_functions_flag():
    ran = run("process")
    assert ran.returncode == 0 and "ran" in ran.stdout, ran.stderr
    # The flag wins over the variable.
    mocked = run("mock", {"MCLE_FUNCTIONS": "process"})
    assert mocked.returncode == 0 and "ran" not in mocked.stdout, mocked.stderr
    refused = run("lambda")
    assert refused.returncode == 2 and "auto" in refused.stderr
