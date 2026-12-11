"""Removes build artifacts in target/<profile> that the current build no longer uses.

Asks cargo (with --message-format=json, which reports fresh units too) for every artifact of the
current workspace build, and of its tests unless --no-tests, then deletes from deps/ and build/
every file or folder whose metadata hash is not among them. In incremental/ it removes the
folders unused for --incremental-days (7). packages/, package-downloads/ and executables stay.

Run after a build:  py scripts/clean-stale-target.py [--release] [--no-tests] [--dry-run] [--incremental-days N]
"""
import argparse
import json
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
HASH = re.compile(r"-([0-9a-f]{16})(?=[./\-]|$)")


def cargo_hashes(args, profile_flag):
    command = ["cargo", *args, "--workspace", "--message-format=json", "-j", "8", *profile_flag]
    run = subprocess.run(command, cwd=ROOT, capture_output=True, text=True, encoding="utf-8")
    if run.returncode != 0:
        sys.exit(f"{' '.join(command)} failed:\n{run.stderr[-4000:]}")
    hashes = set()
    for line in run.stdout.splitlines():
        if not line.startswith("{"):
            continue
        message = json.loads(line)
        paths = list(message.get("filenames") or [])
        if message.get("out_dir"):
            paths.append(message["out_dir"])
        for path in paths:
            hashes.update(HASH.findall(path.replace("\\", "/")))
    return hashes


def size_of(path):
    if path.is_file():
        return path.stat().st_size
    return sum(p.stat().st_size for p in path.rglob("*") if p.is_file())


def remove(path, dry_run):
    size = size_of(path)
    if not dry_run:
        if path.is_dir():
            shutil.rmtree(path)
        else:
            path.unlink()
    return size


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--release", action="store_true")
    parser.add_argument("--no-tests", action="store_true")
    parser.add_argument("--dry-run", action="store_true")
    parser.add_argument("--incremental-days", type=float, default=7.0)
    options = parser.parse_args()
    profile_flag = ["--release"] if options.release else []
    target = ROOT / "target" / ("release" if options.release else "debug")

    keep = cargo_hashes(["build"], profile_flag)
    if not options.no_tests:
        keep |= cargo_hashes(["test", "--no-run"], profile_flag)
    if not keep:
        sys.exit("cargo reported no artifacts; nothing removed")

    freed = 0
    count = 0
    for folder in ("deps", "build"):
        for entry in (target / folder).iterdir() if (target / folder).exists() else []:
            found = HASH.findall(entry.name)
            if found and found[-1] not in keep:
                freed += remove(entry, options.dry_run)
                count += 1

    incremental = target / "incremental"
    if incremental.exists():
        # The folder names carry no metadata hash (a crate's lib and its tests have one folder
        # each under the same name), so only age tells a stale one: rustc touches every folder
        # it compiles into.
        limit = time.time() - options.incremental_days * 86400
        for entry in incremental.iterdir():
            if entry.stat().st_mtime < limit:
                freed += remove(entry, options.dry_run)
                count += 1

    tmp = ROOT / "target" / "tmp"
    if tmp.exists():
        freed += remove(tmp, options.dry_run)
        count += 1

    verb = "would free" if options.dry_run else "freed"
    print(f"{count} entries, {verb} {freed / 2**30:.2f} GiB")


if __name__ == "__main__":
    main()
