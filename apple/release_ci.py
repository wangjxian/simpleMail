"""GitHub release policy. Only a new version tag may publish a release."""

from hashlib import sha256
import json
import os
from pathlib import Path
import plistlib
import re
import sys
import zipfile

from release import MAC, require, run, setting, version


def select(event, ref_type, ref, marketing):
    tag = "v" + marketing
    if event == "workflow_dispatch":
        require((ref_type, ref) == ("branch", "main"), "Run manual builds on main")
        return tag, False
    require((event, ref_type, ref) == ("push", "tag", tag), "Expected a new tag matching " + tag)
    return tag, True


def remote(repo, tag, commit):
    bare = tag.removeprefix("v")
    pages = json.loads(run("gh", "api", "--paginate", "--slurp", f"repos/{repo}/releases?per_page=100"))
    require(isinstance(pages, list) and pages and all(isinstance(page, list) for page in pages),
            "Invalid releases response")
    for page in pages:
        for item in page:
            require(isinstance(item, dict) and isinstance(item.get("tag_name"), str) and item["tag_name"],
                    "Invalid release")
            require(item["tag_name"] not in (tag, bare), "Release already exists")
    # HEAD distinguishes an absent tag from an empty response. Include peeled annotated tags.
    ref = "refs/tags/" + tag
    alias = "refs/tags/" + bare
    lines = run("git", "-c", "credential.helper=", "-c", "credential.helper=!gh auth git-credential",
                "ls-remote", "--exit-code", f"https://github.com/{repo}.git", "HEAD", ref, ref + "^{}", alias)
    refs = {}
    for line in lines.decode().splitlines():
        oid, name = line.split("\t")
        require(name != alias, "Conflicting unprefixed tag already exists")
        require(re.fullmatch("[0-9a-f]{40}", oid) and name in ("HEAD", ref, ref + "^{}") and name not in refs,
                "Invalid remote ref")
        refs[name] = oid
    require("HEAD" in refs and (ref in refs or len(refs) == 1), "Incomplete remote response")
    require(ref in refs, "Missing tag")
    require(refs.get(ref + "^{}", refs[ref]) == commit, "Tag does not point to built commit")
    return refs[ref]


def artifacts(directory, tag, versions, digest):
    stem = f"SimpleMail-{tag}-macos-universal"
    dmg, archive, sums = [directory / name for name in (stem + ".dmg", stem + ".zip", "SHA256SUMS.txt")]
    files = [dmg, archive, sums]
    require(set(directory.iterdir()) == set(files) and all(
        p.is_file() and not p.is_symlink() and p.stat().st_size for p in files), "Unexpected release files")
    require(sha256(sums.read_bytes()).hexdigest() == digest, "Handoff checksum mismatch")
    expected = "".join(f"{sha256(p.read_bytes()).hexdigest()}  {p.name}\n" for p in (dmg, archive))
    require(sums.read_text() == expected, "Package checksum mismatch")
    with zipfile.ZipFile(archive) as package:
        info = plistlib.loads(package.read("SimpleMail.app/Contents/Info.plist"))
        require(info["CFBundleIdentifier"] == MAC and
                (info["CFBundleShortVersionString"], info["CFBundleVersion"]) == versions,
                "ZIP identity or version mismatch")
    return files


def main():
    phase, = sys.argv[1:]
    versions = version()
    label, publish = select(os.environ["GITHUB_EVENT_NAME"], os.environ["GITHUB_REF_TYPE"],
                            os.environ["GITHUB_REF_NAME"], versions[0])
    commit = run("git", "rev-parse", "HEAD").decode().strip()
    event_sha = setting("GITHUB_SHA", "[0-9a-f]{40}")
    require(re.fullmatch("[0-9a-f]{40}", commit) and
            commit == run("git", "rev-parse", event_sha + "^{commit}").decode().strip(),
            "Checkout differs from event")
    repo = setting("GITHUB_REPOSITORY", r"[\w.-]+/[\w.-]+")
    if phase == "select":
        snapshot = remote(repo, label, commit) if publish else ""
        with open(os.environ["GITHUB_OUTPUT"], "a") as out:
            print(f"label={label}\nsnapshot={snapshot}\ncommit={commit}", file=out)
        return
    require(phase == "publish" and publish and commit == os.environ["BUILD_SHA"], "Unexpected publication")
    files = artifacts(Path("dist"), label, versions, setting("SUMS_SHA256", "[0-9a-f]{64}"))
    snapshot = remote(repo, label, commit)
    require(snapshot == os.environ["TAG_SNAPSHOT"], "Tag changed during build")
    run("gh", "release", "create", label, *files, "--repo", repo, "--verify-tag",
        "--target", commit, "--title", f"SimpleMail {label}", "--generate-notes")


if __name__ == "__main__":
    main()
