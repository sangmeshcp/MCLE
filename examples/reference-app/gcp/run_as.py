"""Runs a command as the `service` or the `worker`: its settings and its service account only."""

import base64
import json
import os
import sys

import requests

name, command = sys.argv[1], sys.argv[2:]
spec = json.load(open(os.environ["OUTPUTS"]))[name]["value"]
env = {**os.environ, **spec["env"]}

# Stands in for the service account that Cloud Run or GKE would give the process. A key made
# here, by the admin, lets the unmodified SDKs sign in as it.
key = requests.post(
    f"https://iam.googleapis.com/v1/projects/-/serviceAccounts/{spec['email']}/keys",
    headers={"Authorization": f"Bearer {env['GOOGLE_OAUTH_ACCESS_TOKEN']}"},
    timeout=30,
)
key.raise_for_status()
path = os.path.abspath(f"gcp-{name}.json")
with open(path, "wb") as file:
    file.write(base64.b64decode(key.json()["privateKeyData"]))

# `mcle` points the SDKs at emulator hosts without credentials; this app signs in instead.
for variable in list(env):
    if variable.endswith("_EMULATOR_HOST") or variable.endswith("_EMULATOR_HOST_GRPC"):
        del env[variable]
for variable in ["GOOGLE_OAUTH_ACCESS_TOKEN", "GCE_METADATA_HOST", "GCE_METADATA_IP"]:
    env.pop(variable, None)
env["GOOGLE_APPLICATION_CREDENTIALS"] = path
os.execvpe(command[0], command, env)
