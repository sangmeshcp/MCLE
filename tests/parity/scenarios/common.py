"""Shared by the scenarios. They run against a real account: see docs/record-and-parity.md.

Every resource is named after this run, is deleted by that exact name at the end, and nothing
is ever listed in order to delete it.
"""

import os
import uuid

PREFIX = "mcle-parity-" + uuid.uuid4().hex[:8]
REGION = os.environ.get("AWS_REGION") or "us-east-1"


class Cleanup:
    """Runs the registered deletions in reverse order, each even if another one fails."""

    def __init__(self):
        self.steps = []

    def __enter__(self):
        return self

    def add(self, what, call, **kwargs):
        self.steps.append((what, call, kwargs))

    def done(self, what):
        """The scenario deleted it itself."""
        self.steps = [s for s in self.steps if s[0] != what]

    def __exit__(self, kind, value, traceback):
        left = []
        for what, call, kwargs in reversed(self.steps):
            try:
                call(**kwargs)
            except Exception as e:  # noqa: BLE001 - every step is tried
                left.append(f"{what}: {type(e).__name__}")
        if left:
            print("NOT DELETED, remove by hand:", *left, sep="\n  ")
        return False


def expect_failure(code, code_of, call, *args, **kwargs):
    """As `expect_error`, for SDKs whose errors are not botocore's: `code_of` reads the code."""
    try:
        call(*args, **kwargs)
    except Exception as e:  # noqa: BLE001 - `code_of` decides whether it was the one
        found = code_of(e)
        if found != code:
            raise AssertionError(f"expected {code}, got {found or type(e).__name__}") from e
        return
    raise AssertionError(f"expected {code}")


def required(name, what):
    value = os.environ.get(name)
    if not value:
        raise SystemExit(f"set {name} to {what}")
    return value


def expect_error(code, call, **kwargs):
    from botocore.exceptions import ClientError

    try:
        call(**kwargs)
    except ClientError as e:
        found = e.response["Error"]["Code"]
        if found != code:
            raise AssertionError(f"expected {code}, got {found}") from e
        return
    raise AssertionError(f"expected {code}")
