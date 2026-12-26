"""Runs a command as the `service`, `worker` or `dispatcher`: its settings and identity only."""

import json
import os
import sys

name, command = sys.argv[1], sys.argv[2:]
spec = json.load(open(os.environ["OUTPUTS"]))[name]["value"]
env = {**os.environ, **spec["env"]}

# Stands in for the managed identity of the host: DefaultAzureCredential asks this endpoint,
# as it does on App Service and Container Apps.
for variable in ["AZURE_CLIENT_SECRET", "AZURE_TENANT_ID"]:
    env.pop(variable, None)
env["IDENTITY_ENDPOINT"] = f"{env['MCLE_ENDPOINT']}/msi/token"
env["IDENTITY_HEADER"] = "mcle"
env["AZURE_CLIENT_ID"] = spec["client_id"]
os.execvpe(command[0], command, env)
