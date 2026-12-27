"""Runs a command as the `service` or the `worker`: its settings and its IAM role only."""

import json
import os
import sys

name, command = sys.argv[1], sys.argv[2:]
spec = json.load(open(os.environ["OUTPUTS"]))[name]["value"]
env = {**os.environ, **spec["env"]}

# The SDK assumes the role itself, from a shared config file, so the app has no credential code.
config = os.path.abspath(f"aws-{name}.config")
with open(config, "w") as file:
    file.write(
        "[profile admin]\n"
        f"aws_access_key_id = {env.pop('AWS_ACCESS_KEY_ID')}\n"
        f"aws_secret_access_key = {env.pop('AWS_SECRET_ACCESS_KEY')}\n"
        f"[profile {name}]\nrole_arn = {spec['role_arn']}\nsource_profile = admin\n"
    )
env.pop("AWS_SESSION_TOKEN", None)
env.update(AWS_CONFIG_FILE=config, AWS_SHARED_CREDENTIALS_FILE=os.devnull, AWS_PROFILE=name)
os.execvpe(command[0], command, env)
