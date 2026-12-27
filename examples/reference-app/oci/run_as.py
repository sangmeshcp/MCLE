"""Runs a command as the `service` or the `worker`: its settings and its user only."""

import json
import os
import sys

import oci

name, command = sys.argv[1], sys.argv[2:]
spec = json.load(open(os.environ["OUTPUTS"]))[name]["value"]
env = {**os.environ, **spec["env"]}

# Stands in for the host's principal: the same key, signing as the process's user. MCLE reads
# who signs and does not check the signature; a real user would need its own uploaded key.
admin = oci.config.from_file(os.environ["OCI_CONFIG_FILE"])
env["OCI_CONFIG_FILE"] = os.path.abspath(f"oci-{name}.config")
with open(env["OCI_CONFIG_FILE"], "w") as file:
    file.write(
        f"[DEFAULT]\nuser={spec['user']}\nfingerprint={admin['fingerprint']}\n"
        f"key_file={admin['key_file']}\ntenancy={admin['tenancy']}\nregion={env['REGION']}\n"
    )
os.execvpe(command[0], command, env)
