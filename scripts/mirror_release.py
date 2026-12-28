#!/usr/bin/env python3
"""Verify a GitHub auth-core release and mirror its exact files to GitCode."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import tarfile
import tempfile
import time
from urllib import error, parse, request
import zipfile

SOURCE = "accessaicode/MyCodex-auth-host"
DEST = "gcw_SpGZ48lW/mycodex-auth-host"
GITHUB_API = "https://api.github.com/repos/" + SOURCE
GITCODE_API = "https://api.gitcode.com/api/v5/repos/" + DEST
TARGETS = (
    "x86_64-pc-windows-msvc",
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "aarch64-apple-darwin",
)
MAX_FILE_SIZE = 100 * 1024 * 1024
# Protocol 2 covers 0.2.x releases; protocol 3 starts with the v4-based 0.3.0 core.
PROTOCOL_VERSIONS = (2, 3)
TAG = re.compile(r"auth-core-v(\d+\.\d+\.\d+)")


def require(condition, message):
    if not condition:
        raise ValueError(message)


def sha256(path):
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def call(url, label, data=None, headers=None, method=None, missing_ok=False):
    headers = dict(headers or {})
    headers.setdefault("User-Agent", "MyCodex-auth-release-mirror")
    try:
        with request.urlopen(request.Request(url, data=data, headers=headers, method=method), timeout=120) as response:
            return response.read(MAX_FILE_SIZE + 1)
    except error.HTTPError as failure:
        if missing_ok and failure.code == 404:
            return None
        raise ValueError("{} returned HTTP {}".format(label, failure.code)) from None
    except (error.URLError, OSError):
        raise ValueError("{} could not be reached".format(label)) from None


def json_call(url, label, **kwargs):
    data = call(url, label, **kwargs)
    return None if data is None else json.loads(data)


def download(url, path, label, missing_ok=False):
    headers = {"User-Agent": "MyCodex-auth-release-mirror"}
    try:
        with request.urlopen(request.Request(url, headers=headers), timeout=120) as response:
            with path.open("wb") as output:
                total = 0
                for block in iter(lambda: response.read(1024 * 1024), b""):
                    total += len(block)
                    require(total <= MAX_FILE_SIZE, label + " is too large")
                    output.write(block)
        return True
    except error.HTTPError as failure:
        if missing_ok and failure.code == 404:
            return False
        raise ValueError("{} returned HTTP {}".format(label, failure.code)) from None
    except (error.URLError, OSError):
        raise ValueError("{} could not be reached".format(label)) from None


def expected_names(tag):
    match = TAG.fullmatch(tag)
    require(match is not None, "Expected an auth-core-vX.Y.Z tag")
    version = match.group(1)
    archives = {
        target: "mycodex-auth-host-{}-{}.{}".format(
            version, target, "zip" if "windows" in target else "tar.gz")
        for target in TARGETS
    }
    names = set(archives.values()) | {target + ".json" for target in TARGETS}
    names.update(("release-manifest.json", "SHA256SUMS.txt"))
    return version, archives, names


def verify_archive(path, manifest):
    executable = manifest["executable"]
    expected = {executable, "mycodex-auth-host.manifest.json", "LICENSE", "RUNTIME.md", "dependencies.txt"}
    if path.suffix == ".zip":
        with zipfile.ZipFile(path) as archive:
            require(len(archive.namelist()) == len(expected) and set(archive.namelist()) == expected,
                    "Unexpected Windows package files")
            embedded = json.loads(archive.read("mycodex-auth-host.manifest.json"))
            binary = archive.read(executable)
    else:
        with tarfile.open(path, "r:gz") as archive:
            require(len(archive.getnames()) == len(expected) and set(archive.getnames()) == expected,
                    "Unexpected Unix package files")
            require(archive.getmember(executable).mode == 0o755, "Unix executable mode changed")
            embedded = json.load(archive.extractfile("mycodex-auth-host.manifest.json"))
            binary = archive.extractfile(executable).read()
    require(embedded == manifest, "Embedded executable manifest changed")
    require(hashlib.sha256(binary).hexdigest() == manifest["sha256"], "Executable hash changed")


def verify_release(folder, tag, source_revision):
    version, archives, names = expected_names(tag)
    require(re.fullmatch(r"[0-9a-f]{40}", source_revision) is not None, "Invalid source commit")
    checksums = {}
    for line in (folder / "SHA256SUMS.txt").read_text(encoding="utf-8").splitlines():
        match = re.fullmatch(r"([0-9a-f]{64})  ([A-Za-z0-9_.-]+)", line)
        require(match is not None and match.group(2) not in checksums, "Invalid checksum entry")
        checksums[match.group(2)] = match.group(1)
    require(set(checksums) == names - {"SHA256SUMS.txt"}, "Release checksum list is incomplete")
    for name in names:
        path = folder / name
        require(path.is_file() and not path.is_symlink() and path.stat().st_size <= MAX_FILE_SIZE,
                "Missing or invalid release file: " + name)
        if name in checksums:
            require(sha256(path) == checksums[name], "Release checksum mismatch: " + name)

    index = json.loads((folder / "release-manifest.json").read_text(encoding="utf-8"))
    require(index.get("schemaVersion") == 1 and index.get("protocolVersion") in PROTOCOL_VERSIONS
            and index.get("hostVersion") == version and index.get("sourceRevision") == source_revision,
            "Unexpected release identity")
    assets = index.get("assets")
    require(isinstance(assets, list) and len(assets) == len(TARGETS), "Incomplete target list")
    found = set()
    for asset in assets:
        manifest = asset["manifest"]
        target = manifest["target"]
        require(target in TARGETS and target not in found, "Duplicate or unexpected target")
        found.add(target)
        archive_name = archives[target]
        require(asset["archive"] == archive_name and asset["sha256"] == checksums[archive_name]
                and asset["size"] == (folder / archive_name).stat().st_size,
                "Archive metadata mismatch")
        require(manifest.get("schemaVersion") == 1 and manifest.get("protocolVersion") in PROTOCOL_VERSIONS
                and manifest.get("hostVersion") == version and manifest.get("sourceRevision") == source_revision
                and manifest.get("sourceDirty") is False
                and manifest.get("upstreamRevision") == index.get("upstreamRevision")
                and manifest.get("executable") == "mycodex-auth-host" + (".exe" if "windows" in target else ""),
                "Invalid target manifest")
        require(json.loads((folder / (target + ".json")).read_text(encoding="utf-8")) == asset,
                "Sidecar manifest mismatch")
        verify_archive(folder / archive_name, manifest)
    require(found == set(TARGETS), "Missing target")
    return {name: sha256(folder / name) for name in names}


def source_release(folder, tag):
    _, _, names = expected_names(tag)
    release = json_call(GITHUB_API + "/releases/tags/" + tag, "GitHub Release",
                        headers={"Accept": "application/vnd.github+json"})
    commit = json_call(GITHUB_API + "/commits/" + tag, "GitHub tag",
                       headers={"Accept": "application/vnd.github+json"})["sha"]
    require(release.get("tag_name") == tag and release.get("draft") is False,
            "GitHub Release is missing or unpublished")
    assets = {asset["name"]: asset for asset in release["assets"]}
    require(set(assets) == names and len(release["assets"]) == len(names), "Unexpected GitHub Release files")
    for name in sorted(names):
        asset = assets[name]
        require(0 < asset["size"] <= MAX_FILE_SIZE, "Unexpected GitHub asset size")
        require(asset["browser_download_url"].startswith(
            "https://github.com/{}/releases/download/{}/".format(SOURCE, tag)),
            "Unexpected GitHub asset URL")
        download(asset["browser_download_url"], folder / name, "GitHub asset " + name)
        require((folder / name).stat().st_size == asset["size"], "GitHub asset size changed")
    return commit, verify_release(folder, tag, commit)


def latest_tag():
    # The auth workflow publishes with --latest=false, so /releases/latest can be stale.
    versions = {}
    page = 1
    while True:
        releases = json_call(GITHUB_API + f"/releases?per_page=100&page={page}", "GitHub Releases",
                             headers={"Accept": "application/vnd.github+json"})
        require(isinstance(releases, list), "Invalid GitHub release list")
        for release in releases:
            if release.get("draft") is not False or release.get("prerelease") is not False:
                continue
            match = TAG.fullmatch(release.get("tag_name", ""))
            if match:
                versions[tuple(map(int, match[1].split(".")))] = match[0]
        if len(releases) < 100:
            break
        page += 1
    require(versions, "No published stable authentication core release found")
    return versions[max(versions)]


def gitcode_url(path, token=None):
    url = GITCODE_API + "/" + path
    if token:
        url += ("&" if "?" in url else "?") + "access_token=" + parse.quote(token, safe="")
    return url


def mirror(folder, tag, source_revision, checksums, token):
    release_path = "releases/tags/" + tag
    existing = json_call(gitcode_url(release_path, token), "GitCode Release", missing_ok=True)
    if existing is None:
        body = json.dumps({
            "tag_name": tag,
            "name": "MyCodex authentication core " + tag,
            "body": "Verified mirror of https://github.com/{}/releases/tag/{}\nSource commit: {}".format(
                SOURCE, tag, source_revision),
            "target_commitish": "main",
        }).encode("utf-8")
        json_call(gitcode_url("releases", token), "Create GitCode Release", data=body, method="POST",
                  headers={"Content-Type": "application/json"})

    for name in sorted(checksums):
        public_url = gitcode_url("releases/{}/attach_files/{}/download".format(
            tag, parse.quote(name, safe="")))
        with tempfile.TemporaryDirectory() as check_dir:
            published = Path(check_dir) / name
            if download(public_url, published, "GitCode attachment " + name, missing_ok=True):
                require(sha256(published) == checksums[name], "Published attachment differs: " + name)
                print("Already mirrored:", name)
                continue
        upload = json_call(gitcode_url("releases/{}/upload_url?file_name={}".format(
            tag, parse.quote(name, safe="")), token), "GitCode upload URL")
        require(upload["url"].startswith("https://") and isinstance(upload["headers"], dict),
                "Invalid GitCode upload instructions")
        call(upload["url"], "Upload " + name, data=(folder / name).read_bytes(),
             headers=upload["headers"], method="PUT")
        for attempt in range(3):
            with tempfile.TemporaryDirectory() as check_dir:
                published = Path(check_dir) / name
                if download(public_url, published, "GitCode attachment " + name, missing_ok=True):
                    require(sha256(published) == checksums[name], "Uploaded attachment differs: " + name)
                    print("Mirrored and verified:", name)
                    break
            time.sleep(2)
        else:
            raise ValueError("Uploaded attachment is not publicly downloadable: " + name)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("tag", nargs="?", help="Published GitHub tag; defaults to the highest stable auth-core version")
    parser.add_argument("--check-source", action="store_true", help="Verify GitHub files without publishing")
    args = parser.parse_args()
    token = os.environ.get("GITCODE_TOKEN", "").strip()
    require(args.check_source or token, "GITCODE_TOKEN is required to publish")
    tag = args.tag or latest_tag()
    print("Checking GitHub Release", tag, flush=True)
    expected_names(tag)
    with tempfile.TemporaryDirectory() as directory:
        folder = Path(directory)
        revision, checksums = source_release(folder, tag)
        print("Verified GitHub Release", tag, "at", revision)
        if not args.check_source:
            mirror(folder, tag, revision, checksums, token)
            print("Verified GitCode Release", tag)


if __name__ == "__main__":
    try:
        main()
    except (ValueError, KeyError, OSError, json.JSONDecodeError) as failure:
        raise SystemExit(str(failure)) from None
