"""pytest fixtures: ``mcle`` (one instance per session, so one per xdist worker) and
``mcle_sandbox`` (per test)."""

from __future__ import annotations

import os
import sys
import urllib.parse

import pytest

from .client import DEFAULT_SANDBOX, Client, McleError
from .instance import Instance

# Ambient settings that would send a client somewhere else or with other credentials.
_CONFLICTING = (
    "AWS_PROFILE",
    "AWS_DEFAULT_PROFILE",
    "AWS_SESSION_TOKEN",
    "AWS_SECURITY_TOKEN",
    "AWS_IGNORE_CONFIGURED_ENDPOINT_URLS",
)


def pytest_addoption(parser):
    parser.addini(
        "mcle_keep_default_state",
        "do not reset the default sandbox before each mcle_sandbox test",
        type="bool",
        default=False,
    )


def _forget_boto3_session():
    # boto3's default session keeps the credentials it first resolved, which would route a
    # later test's calls to an earlier sandbox.
    boto3 = sys.modules.get("boto3")
    if boto3 is not None:
        boto3.DEFAULT_SESSION = None


def _apply_env(patch, url, env):
    for name in list(os.environ):
        if name in _CONFLICTING or name.startswith("AWS_ENDPOINT_URL_"):
            patch.delenv(name)
    for name, value in env.items():
        patch.setenv(name, value)
    host = urllib.parse.urlsplit(url).hostname
    for name in ("NO_PROXY", "no_proxy"):
        hosts = [h for h in os.environ.get(name, "").split(",") if h]
        patch.setenv(name, ",".join(dict.fromkeys(hosts + ["localhost", "127.0.0.1", host])))
    _forget_boto3_session()


@pytest.fixture(scope="session")
def mcle():
    """A client for the session's instance, with the client variables set.

    Uses ``MCLE_ENDPOINT`` if set, else a container of ``MCLE_IMAGE``, else the binary from
    ``MCLE_BIN`` or ``PATH``.
    """
    instance = None
    attach = os.environ.get("MCLE_ENDPOINT")
    try:
        if attach:
            client = Client(attach, owned=False)
            client._call("GET", "ready")
        else:
            if os.environ.get("MCLE_IMAGE"):
                from .container import Container

                instance = Container(os.environ["MCLE_IMAGE"])
            else:
                instance = Instance()
            client = instance.client
    except McleError as e:
        pytest.fail(f"mcle: {e}", pytrace=False)
    env = client._call("GET", "env")
    if instance:
        env.update(instance.wire_env())
    client.env = env
    with pytest.MonkeyPatch.context() as patch:
        _apply_env(patch, client.url, env)
        try:
            yield client
        finally:
            _forget_boto3_session()
            if instance:
                instance.stop()


@pytest.fixture
def mcle_sandbox(mcle, request, monkeypatch):
    """A fresh sandbox for one test, with the client variables pointing at it."""
    if mcle.owned and not request.config.getini("mcle_keep_default_state"):
        # Clients of clouds other than AWS land in the default sandbox.
        mcle._call("POST", "reset", sandbox=DEFAULT_SANDBOX)
    with mcle.sandbox() as sandbox:
        _apply_env(monkeypatch, mcle.url, sandbox.env)
        try:
            yield sandbox
        finally:
            _forget_boto3_session()
