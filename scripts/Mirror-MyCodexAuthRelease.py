"""Read a tagged public release with gh and reuse the GitCode mirror verifier."""
import argparse
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import tempfile

SOURCE = "accessaicode/MyCodex-auth-host"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("tag", help="Published auth-core-vX.Y.Z tag")
    parser.add_argument("--mirror-root", type=Path, default=Path(__file__).resolve().parents[1],
                        help="Override the checkout containing scripts/mirror_release.py")
    parser.add_argument("--check-source", action="store_true")
    args = parser.parse_args()
    tool = args.mirror_root / "scripts" / "mirror_release.py"
    if not tool.is_file():
        parser.error("Missing scripts/mirror_release.py in the selected checkout")
    spec = importlib.util.spec_from_file_location("gitcode_mirror", tool)
    mirror = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mirror)
    mirror.SOURCE = SOURCE  # The public release description links to the actual build.
    _, _, names = mirror.expected_names(args.tag)
    token = os.environ.get("GITCODE_TOKEN", "").strip()
    mirror.require(args.check_source or token, "GITCODE_TOKEN is required to publish")
    metadata = json.loads(subprocess.check_output([
        "gh", "release", "view", args.tag, "--repo", SOURCE, "--json", "tagName,isDraft,assets"]))
    mirror.require(metadata["tagName"] == args.tag and metadata["isDraft"] is False,
                   "Expected a published release")
    assets = metadata["assets"]
    mirror.require(len(assets) == len(names) and {a["name"] for a in assets} == names
                   and all(0 < a["size"] <= mirror.MAX_FILE_SIZE for a in assets),
                   "Unexpected release assets")
    revision = subprocess.check_output([
        "gh", "api", f"repos/{SOURCE}/commits/{args.tag}", "--jq", ".sha"], text=True).strip()
    with tempfile.TemporaryDirectory() as directory:
        folder = Path(directory)
        subprocess.run(["gh", "release", "download", args.tag, "--repo", SOURCE,
                        "--dir", directory], check=True)
        checksums = mirror.verify_release(folder, args.tag, revision)
        print("Verified GitHub Release", args.tag, "at", revision, flush=True)
        if not args.check_source:
            mirror.mirror(folder, args.tag, revision, checksums, token)
            print("Verified GitCode Release", args.tag)


if __name__ == "__main__":
    try:
        main()
    except (ValueError, KeyError, OSError, subprocess.CalledProcessError) as failure:
        raise SystemExit(str(failure)) from None
