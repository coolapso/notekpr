#!/usr/bin/env python3
"""The apt repository's files, from the packages in it (scripts/release-apt-repo.sh).

    scripts/apt-index.py REPO DEBS [--version X.Y.Z] [--keep N]

REPO is the repository as it is published (dists/, pool/). The .deb files in
DEBS are added to its pool, versions older than the newest N+1 of each
package leave it, and what apt reads is written again from what is there:

    pool/main/n/notekpr-cli/notekpr-cli_1.2.3_amd64.deb
    dists/stable/main/binary-amd64/Packages, .gz, .xz
    dists/stable/main/binary-amd64/by-hash/SHA256/<the three, by their hash>
    dists/stable/Release

Release is left unsigned: the script signs it. It is only written when
something in it changed, so that publishing twice changes nothing.

The by-hash copies let a cache keep every file but the signed one for good:
apt asks for the index its Release names by hash, so an older Release still
finds the index it was made with. They are small and never removed.

Nothing here needs Debian's tools: a .deb is an `ar` archive whose
control.tar holds the fields apt wants, and the rest is checksums.
"""

import argparse
import gzip
import hashlib
import io
import lzma
import re
import shutil
import sys
import tarfile
from email.utils import formatdate
from functools import cmp_to_key
from pathlib import Path

SUITE = "stable"
COMPONENT = "main"
ARCHITECTURES = ["amd64", "arm64"]


def control_of(deb: Path) -> str:
    """The control file of a .deb, as text."""
    with deb.open("rb") as f:
        if f.read(8) != b"!<arch>\n":
            sys.exit(f"{deb} is not a .deb")
        while header := f.read(60):
            name = header[:16].decode().strip().rstrip("/")
            size = int(header[48:58])
            if name.startswith("control.tar"):
                try:
                    with tarfile.open(fileobj=io.BytesIO(f.read(size)), mode="r:*") as tar:
                        for member in tar:
                            if member.name.lstrip("./") == "control":
                                return tar.extractfile(member).read().decode()
                except tarfile.ReadError:
                    sys.exit(f"{deb}: can't read {name} (gzip, xz and plain are what this knows)")
                break
            f.seek(size + size % 2, 1)
    sys.exit(f"{deb} has no control file")


def field(control: str, name: str) -> str:
    found = re.search(rf"^{name}:[ \t]*(.*)$", control, re.MULTILINE)
    if not found:
        sys.exit(f"a package has no {name}")
    return found.group(1).strip()


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as f:
        while chunk := f.read(1 << 20):
            digest.update(chunk)
    return digest.hexdigest()


def order(c: str) -> int:
    # Debian's: ~ before the end, letters before everything else.
    if c == "~":
        return -1
    if c.isalpha():
        return ord(c)
    return ord(c) + 256


def compare_part(a: str, b: str) -> int:
    while a or b:
        na = re.match(r"\D*", a).group()
        nb = re.match(r"\D*", b).group()
        for i in range(max(len(na), len(nb))):
            ca = order(na[i]) if i < len(na) else 0
            cb = order(nb[i]) if i < len(nb) else 0
            if ca != cb:
                return -1 if ca < cb else 1
        a, b = a[len(na):], b[len(nb):]
        da = re.match(r"\d*", a).group()
        db = re.match(r"\d*", b).group()
        if int(da or 0) != int(db or 0):
            return -1 if int(da or 0) < int(db or 0) else 1
        a, b = a[len(da):], b[len(db):]
    return 0


def compare_versions(a: str, b: str) -> int:
    """As dpkg --compare-versions: epoch, upstream version, revision."""

    def split(v):
        epoch, _, rest = v.rpartition(":") if ":" in v else ("0", "", v)
        upstream, _, revision = rest.rpartition("-") if "-" in rest else (rest, "", "")
        return int(epoch or 0), upstream, revision

    ea, ua, ra = split(a)
    eb, ub, rb = split(b)
    if ea != eb:
        return -1 if ea < eb else 1
    return compare_part(ua, ub) or compare_part(ra, rb)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("repo", type=Path)
    parser.add_argument("debs", type=Path)
    parser.add_argument("--version", help="the version every package in DEBS must be")
    parser.add_argument("--keep", type=int, default=3, help="versions kept before the newest")
    args = parser.parse_args()

    pool = args.repo / "pool" / COMPONENT
    dist = args.repo / "dists" / SUITE

    # 1. The new packages into the pool, under the name apt expects.
    debs = sorted(args.debs.glob("*.deb"))
    if not debs:
        sys.exit(f"No .deb files in {args.debs}")
    for deb in debs:
        control = control_of(deb)
        package, version, arch = (field(control, n) for n in ("Package", "Version", "Architecture"))
        if args.version and version != args.version:
            sys.exit(f"{deb} is version {version}, not {args.version}")
        if arch not in ARCHITECTURES:
            sys.exit(f"{deb} is for {arch}, which the repository doesn't have")
        to = pool / package[0] / package / f"{package}_{version}_{arch}.deb"
        if to.exists():
            # What is published stays: caches hold it for good, under this name.
            if sha256(to) != sha256(deb):
                print(f"{to.name} is published already, and differs from {deb}: the published one stays")
            continue
        to.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(deb, to)

    # 2. What the pool holds, and what leaves it.
    packages = {}  # (package, arch) -> [(version, path, control)]
    for path in sorted(pool.rglob("*.deb")):
        control = control_of(path)
        key = (field(control, "Package"), field(control, "Architecture"))
        packages.setdefault(key, []).append((field(control, "Version"), path, control))
    for key, versions in packages.items():
        versions.sort(key=cmp_to_key(lambda a, b: compare_versions(a[0], b[0])))
        for _, path, _ in versions[: -(args.keep + 1)]:
            path.unlink()
        packages[key] = versions[-(args.keep + 1):]

    # 3. Each architecture's index, plain and compressed, and by hash.
    listed = []  # (path under dists/stable, size, sha256)
    for arch in ARCHITECTURES:
        stanzas = []
        for (package, a), versions in sorted(packages.items()):
            if a != arch:
                continue
            for _, path, control in versions:
                stanzas.append(
                    f"{control.strip()}\n"
                    f"Filename: {path.relative_to(args.repo).as_posix()}\n"
                    f"Size: {path.stat().st_size}\n"
                    f"SHA256: {sha256(path)}\n"
                )
        plain = "\n".join(stanzas).encode()
        zipped = io.BytesIO()
        with gzip.GzipFile(filename="", mode="wb", fileobj=zipped, mtime=0) as f:
            f.write(plain)
        folder = dist / COMPONENT / f"binary-{arch}"
        (folder / "by-hash" / "SHA256").mkdir(parents=True, exist_ok=True)
        for name, data in (
            ("Packages", plain),
            ("Packages.gz", zipped.getvalue()),
            ("Packages.xz", lzma.compress(plain)),
        ):
            digest = hashlib.sha256(data).hexdigest()
            for to in (folder / name, folder / "by-hash" / "SHA256" / digest):
                if not to.exists() or to.read_bytes() != data:
                    to.write_bytes(data)
            listed.append((f"{COMPONENT}/binary-{arch}/{name}", len(data), digest))

    # 4. Release, which names them: the one file apt trusts by its signature.
    body = (
        "Origin: notekpr\n"
        "Label: notekpr\n"
        f"Suite: {SUITE}\n"
        f"Codename: {SUITE}\n"
        f"Architectures: {' '.join(ARCHITECTURES)}\n"
        f"Components: {COMPONENT}\n"
        "Description: notekpr's command-line client and desktop app\n"
        "Acquire-By-Hash: yes\n"
        "SHA256:\n" + "".join(f" {digest} {size:>8} {path}\n" for path, size, digest in listed)
    )
    release = dist / "Release"
    without_date = lambda text: re.sub(r"^Date:.*\n", "", text, flags=re.MULTILINE)  # noqa: E731
    if release.exists() and without_date(release.read_text()) == body:
        return
    release.write_text(body.replace("Suite:", f"Date: {formatdate(usegmt=True).replace('GMT', 'UTC')}\nSuite:", 1))


if __name__ == "__main__":
    main()
