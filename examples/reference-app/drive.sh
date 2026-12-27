#!/bin/sh
# Inside MCLE: starts the service and the worker, then checks the outcome.
set -eu
python3 run_as.py service python3 service.py &
service=$!
python3 run_as.py worker python3 worker.py &
worker=$!
dispatcher=
if [ -f dispatcher.py ]; then
  python3 run_as.py dispatcher python3 dispatcher.py &
  dispatcher=$!
fi
trap 'kill "$service" "$worker" $dispatcher 2>/dev/null || true' EXIT
python3 check.py
