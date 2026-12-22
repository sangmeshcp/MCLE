#!/usr/bin/env python3
"""Builds one wheel per platform that installs the prebuilt `mcle` binary. Standard library only."""

import argparse
import base64
import hashlib
import io
import re
import sys
import tarfile
import zipfile
from pathlib import Path

# The Linux binaries are static, so one wheel serves both glibc and musl systems.
PLATFORMS = {
    "x86_64-unknown-linux-musl": "manylinux2014_x86_64.musllinux_1_1_x86_64",
    "aarch64-unknown-linux-musl": "manylinux2014_aarch64.musllinux_1_1_aarch64",
    "universal-apple-darwin": "macosx_11_0_universal2",
}

ROOT = Path(__file__).resolve().parents[2]


def fail(message):
    sys.exit(f"build_wheels: {message}")


def verified(dist, name):
    sums = dict(
        reversed(line.split(maxsplit=1))
        for line in (dist / "SHA256SUMS").read_text().splitlines()
        if line.strip()
    )
    data = (dist / name).read_bytes()
    if name not in sums:
        fail(f"SHA256SUMS has no entry for {name}")
    if hashlib.sha256(data).hexdigest() != sums[name]:
        fail(f"checksum mismatch for {name}")
    return data


def wheel(out, version, platform, files):
    tag = f"py3-none-{platform}"
    info = f"mcle-{version}.dist-info"
    files[f"{info}/WHEEL"] = (
        (
            "Wheel-Version: 1.0\nGenerator: mcle-build-wheels\nRoot-Is-Purelib: false\n"
            + "".join(f"Tag: py3-none-{p}\n" for p in platform.split("."))
        ).encode(),
        0o644,
    )
    record = []
    path = out / f"mcle-{version}-{tag}.whl"
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as z:
        for name, (data, mode) in files.items():
            entry = zipfile.ZipInfo(name, date_time=(1980, 1, 1, 0, 0, 0))
            entry.external_attr = (0o100000 | mode) << 16
            entry.compress_type = zipfile.ZIP_DEFLATED
            z.writestr(entry, data)
            digest = base64.urlsafe_b64encode(hashlib.sha256(data).digest()).rstrip(b"=").decode()
            record.append(f"{name},sha256={digest},{len(data)}")
        record.append(f"{info}/RECORD,,")
        z.writestr(f"{info}/RECORD", "\n".join(record) + "\n")
    print(path)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--tag", required=True, help="release tag, such as v0.1.0")
    p.add_argument("--dist", required=True, type=Path, help="release archives and SHA256SUMS")
    p.add_argument("--out", required=True, type=Path)
    args = p.parse_args()
    m = re.fullmatch(r"v(\d+\.\d+\.\d+)(?:-rc\.(\d+))?", args.tag)
    if not m:
        fail(f"bad tag {args.tag!r}")
    base, rc = m.groups()
    version = base + (f"rc{rc}" if rc else "")
    args.out.mkdir(parents=True, exist_ok=True)
    for target, platform in PLATFORMS.items():
        root = f"mcle-{base}-{target}"
        archive = verified(args.dist, f"{root}.tar.gz")
        with tarfile.open(fileobj=io.BytesIO(archive), mode="r:gz") as tar:
            binary = tar.extractfile(f"{root}/mcle").read()
        info = f"mcle-{version}.dist-info"
        metadata = (
            "Metadata-Version: 2.1\n"
            f"Name: mcle\nVersion: {version}\n"
            "Summary: Local emulator for AWS, Azure, Google Cloud, OCI and IBM Cloud\n"
            "Home-page: https://github.com/sangmeshcp/MCLE\n"
            "License: Apache-2.0\n"
            "Requires-Python: >=3.8\n"
            "Description-Content-Type: text/markdown\n\n"
            "Installs the `mcle` binary. See https://github.com/sangmeshcp/MCLE\n"
        )
        wheel(
            args.out,
            version,
            platform,
            {
                f"mcle-{version}.data/scripts/mcle": (binary, 0o755),
                f"{info}/METADATA": (metadata.encode(), 0o644),
                f"{info}/LICENSE": ((ROOT / "LICENSE").read_bytes(), 0o644),
            },
        )


if __name__ == "__main__":
    main()
