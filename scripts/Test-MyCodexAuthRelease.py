#!/usr/bin/env python3
"""Offline checks for complete, pinned multi-platform release assembly."""
import importlib.util
import json
import os
from pathlib import Path
import tarfile
import tempfile
from unittest.mock import patch
import zipfile

import mirror_release as mirror

spec = importlib.util.spec_from_file_location("release", Path(__file__).with_name("Release-MyCodexAuthCore.py"))
release = importlib.util.module_from_spec(spec)
spec.loader.exec_module(release)


def rejects(action):
    try:
        action()
    except (ValueError, FileNotFoundError):
        return
    raise AssertionError("Invalid release was accepted")


def check_mirror_selection():
    stable = dict(tag_name="auth-core-v0.9.9", draft=False, prerelease=False)
    excluded = [dict(stable, tag_name="auth-core-v2.0.0", draft=True),
                dict(stable, tag_name="auth-core-v1.5.0", prerelease=True),
                dict(stable, tag_name="desktop-v9.0.0")]
    pages = [[stable] * 97 + excluded, [dict(stable, tag_name="auth-core-v0.10.0")]]
    with patch.object(mirror, "json_call", side_effect=pages) as fetch:
        assert mirror.latest_tag() == "auth-core-v0.10.0"
        assert fetch.call_args.args[0].endswith("page=2")
    with patch.object(mirror, "json_call", return_value=excluded):
        rejects(mirror.latest_tag)

    # Verification must never upload, even on a machine configured for publication.
    with patch.dict(os.environ, GITCODE_TOKEN="fixture"), \
            patch("sys.argv", ["mirror_release.py", stable["tag_name"], "--check-source"]), \
            patch.object(mirror, "source_release", return_value=("a" * 40, {})), \
            patch.object(mirror, "mirror") as publish, patch("builtins.print"):
        mirror.main()
        publish.assert_not_called()


def main():
    check_mirror_selection()
    revision = "a" * 40
    with tempfile.TemporaryDirectory() as temporary:
        root = Path(temporary)
        output = root / "release"
        for target in release.TARGETS:
            package = root / target
            package.mkdir()
            name = release.NAME + (".exe" if "windows" in target else "")
            (package / name).write_bytes(b"synthetic executable")
            (package / name).chmod(0o755)
            for filename in ("LICENSE", "RUNTIME.md", "dependencies.txt"):
                (package / filename).write_text("fixture", encoding="utf-8")
            manifest = dict(schemaVersion=1, hostVersion="0.6.2", protocolVersion=3,
                            vaultProtocolVersion=1, supportsSyncAll=True, guardedVaultWrites=True,
                            upstreamRevision=release.UPSTREAM, sourceRevision=revision,
                            sourceDirty=False, target=target, executable=name,
                            sha256=release.digest(package / name))
            release.write_json(package / release.MANIFEST, manifest)
            release.pack(package, output, target, revision)
            archive = output / release.archive_name(manifest)
            if "windows" in target:
                with zipfile.ZipFile(archive) as bundle:
                    assert name in bundle.namelist()
                    assert json.loads(bundle.read(release.MANIFEST)) == manifest
            else:
                with tarfile.open(archive) as bundle:
                    assert bundle.getmember(name).mode & 0o100
                    assert json.load(bundle.extractfile(release.MANIFEST)) == manifest
            for flag in ("guardedVaultWrites", "supportsSyncAll", "vaultProtocolVersion"):
                rejects(lambda: release.validate(dict(manifest, **{flag: False}), target, revision))
            rejects(lambda: release.validate(dict(manifest, sourceDirty=True), target, revision))
            rejects(lambda: release.validate(dict(manifest, sourceRevision="b" * 40), target, revision))
        tag = "auth-core-v0.6.2"
        index = release.assemble(output, revision, tag)
        assert len(index["assets"]) == 4
        assert len((output / "SHA256SUMS.txt").read_text().splitlines()) == 9
        checksums = mirror.verify_release(output, tag, revision)
        assert len(checksums) == 10
        rejects(lambda: mirror.verify_release(output, tag, "b" * 40))

        def conflicting_download(url, path, *args, **kwargs):
            path.write_bytes(b"other")
            return True

        with patch.object(mirror, "json_call", return_value={}) as api, \
                patch.object(mirror, "download", side_effect=conflicting_download):
            rejects(lambda: mirror.mirror(output, tag, revision, checksums, "fixture"))
            api.assert_called_once()
        rejects(lambda: release.assemble(output, revision, "auth-core-v9.0.0"))
        asset = index["assets"][0]
        original = (output / asset["archive"]).read_bytes()
        (output / asset["archive"]).write_bytes(b"corrupt")
        rejects(lambda: release.assemble(output, revision))
        rejects(lambda: mirror.verify_release(output, tag, revision))
        (output / asset["archive"]).write_bytes(original)
        (output / (release.TARGETS[-1] + ".json")).unlink()
        rejects(lambda: release.assemble(output, revision))
    print("Authentication release checks passed.")


if __name__ == "__main__":
    main()
