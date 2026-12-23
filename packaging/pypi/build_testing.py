#!/usr/bin/env python3
"""Builds the `mcle-testing` wheel and sdist at a release's version. Needs the `build` package."""

import argparse
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

from build_wheels import ROOT, versions


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--tag", required=True, help="release tag, such as v0.2.0")
    p.add_argument("--out", required=True, type=Path)
    args = p.parse_args()
    version = versions(args.tag)[1]
    with tempfile.TemporaryDirectory() as tmp:
        stage = Path(tmp) / "mcle-testing"
        source = ROOT / "integrations" / "python"
        shutil.copytree(
            source / "src", stage / "src", ignore=shutil.ignore_patterns("__pycache__", "*.egg-info")
        )
        shutil.copy(source / "README.md", stage)
        shutil.copy(ROOT / "LICENSE", stage)
        project, n = re.subn(
            r'(?m)^version = ".*"$', f'version = "{version}"', (source / "pyproject.toml").read_text()
        )
        if n != 1:
            sys.exit("build_testing: expected one version line in pyproject.toml")
        (stage / "pyproject.toml").write_text(project)
        subprocess.run(
            [sys.executable, "-m", "build", "--outdir", str(args.out.resolve()), str(stage)],
            check=True,
        )


if __name__ == "__main__":
    main()
