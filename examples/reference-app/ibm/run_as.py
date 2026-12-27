"""Runs a command as the `service` or the `worker`: its settings and its API key only."""

import json
import os
import sys

name, command = sys.argv[1], sys.argv[2:]
spec = json.load(open(os.environ["OUTPUTS"]))[name]["value"]
env = {**os.environ, **spec["env"], "IBMCLOUD_API_KEY": spec["apikey"]}
env.pop("IC_API_KEY", None)
os.execvpe(command[0], command, env)
