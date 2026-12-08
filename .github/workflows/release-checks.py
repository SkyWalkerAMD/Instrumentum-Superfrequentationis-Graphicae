"""Bind a release to successful, annotation-free Actions checks for its exact commit."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
from urllib.parse import quote


def api(path, paginate=False):
    args = ["gh", "api"]
    if paginate:
        args.extend(["--paginate", "--slurp"])
    args.append(f"repos/{os.environ['GITHUB_REPOSITORY']}/{path}")
    return json.loads(subprocess.check_output(args))


def check_suite(run, active_check=None):
    pages = api(f"check-suites/{run['check_suite_id']}/check-runs?filter=all&per_page=100", paginate=True)
    checks = [check for page in pages for check in page["check_runs"]]
    ids = {check["id"] for check in checks}
    job_pages = api(f"actions/runs/{run['id']}/jobs?filter=latest&per_page=100", paginate=True)
    job_checks = {int(job["check_run_url"].rsplit("/", 1)[1]) for page in job_pages for job in page["jobs"]}
    if (not job_checks or not job_checks <= ids or len(ids) != pages[0]["total_count"]
            or (active_check is not None and (active_check not in ids or len(ids) < 2))):
        raise SystemExit("GitHub did not return the expected check suite for " + run["html_url"])
    for check in checks:
        state = (check["status"], check["conclusion"])
        expected = ("in_progress", None) if check["id"] == active_check else ("completed", "success")
        annotations = check["output"]["annotations_count"]
        print(f"{check['name']}: {state}, annotations={annotations}")
        if state != expected or annotations != 0:
            raise SystemExit("Check did not pass the release gate: " + check["html_url"])


def tag_commit():
    tag = os.environ["GITHUB_REF_NAME"]
    if not re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+", tag) or os.environ["GITHUB_REF_TYPE"] != "tag":
        raise SystemExit("Expected a version tag")
    ref = api("git/ref/tags/" + quote(tag, safe=""))["object"]
    if ref["type"] != "tag":
        raise SystemExit("An annotated release tag is required")
    annotation = api("git/tags/" + ref["sha"])
    if annotation["tag"] != tag or annotation["object"]["type"] != "commit":
        raise SystemExit("Expected an annotated tag pointing directly to a commit")
    commit = annotation["object"]["sha"]
    run = api("actions/runs/" + os.environ["GITHUB_RUN_ID"])
    if (run["event"], run["head_branch"], run["head_sha"]) != ("push", tag, commit):
        raise SystemExit("The current tag has moved or differs from the commit in this workflow run")
    return commit


def select_main():
    commit = tag_commit()
    runs = api(f"actions/workflows/linux.yml/runs?branch=main&event=push&head_sha={commit}&per_page=1")
    if not runs["workflow_runs"]:
        raise SystemExit("No push workflow on main for commit " + commit)
    main = runs["workflow_runs"][0]
    if (main["head_branch"], main["event"], main["head_sha"], main["status"], main["conclusion"]) != (
        "main", "push", commit, "completed", "success"
    ) or main["head_repository"]["full_name"] != os.environ["GITHUB_REPOSITORY"]:
        raise SystemExit("The latest main push for this commit must have completed successfully")
    check_suite(main)
    name = "rocky8-release-and-rpm"
    artifacts = api(f"actions/runs/{main['id']}/artifacts?name={name}&per_page=100")
    matches = [a for a in artifacts["artifacts"] if a["name"] == name and not a["expired"]]
    if len(matches) != 1 or matches[0]["size_in_bytes"] <= 0:
        raise SystemExit("Expected one unexpired Rocky build artifact for " + main["html_url"])
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
        print(f"run={main['id']}\nartifact={matches[0]['id']}\ncommit={commit}", file=output)
    print(f"Using {main['html_url']} at {commit}, artifact {matches[0]['id']}")


def publish(directory, commit):
    tag = os.environ["GITHUB_REF_NAME"]
    if tag_commit() != commit:
        raise SystemExit("The tag no longer matches the compared binaries")
    version = tag[1:]
    names = {f"isg-{version}-src.tar.gz"}
    for package in ("isg", "isg-gui"):
        names.add(f"{package}-{version}-1.el8.x86_64.rpm")
        names.update(f"{package}_{version}-1_ubuntu{major}.04_amd64.deb" for major in (22, 24, 26))
    if {entry.name for entry in directory.iterdir()} != names | {"SHA256SUMS"}:
        raise SystemExit("The release artifact does not contain the expected package and source inventory")
    digests = {}
    for name in sorted(names | {"SHA256SUMS"}):
        with (directory / name).open("rb") as stream:
            digests[name] = hashlib.file_digest(stream, "sha256").hexdigest()
    manifest = "".join(f"{digests[name]}  {name}\n" for name in sorted(names)).encode("ascii")
    if (directory / "SHA256SUMS").read_bytes() != manifest:
        raise SystemExit("The release manifest differs from the measured assets")

    def release_command(*args):
        subprocess.run(["gh", "release", *args, "--repo", os.environ["GITHUB_REPOSITORY"]], check=True)

    def find_release():
        pages = api("releases?per_page=100", paginate=True)
        matches = [release for page in pages for release in page if release["tag_name"] == tag]
        if len(matches) > 1:
            raise SystemExit("Multiple releases refer to the same tag")
        return matches[0] if matches else None

    release = find_release()
    if release is None:
        release_command("create", tag, "--draft", "--verify-tag", "--target", commit,
                        "--title", "ISG " + tag, "--generate-notes")
        release = find_release()
    if release is None or release["prerelease"]:
        raise SystemExit("Could not resolve the stable release for the verified tag")
    endpoint = f"releases/{release['id']}/assets?per_page=100"

    def verified_names():
        found = set()
        for page in api(endpoint, paginate=True):
            for asset in page:
                name = asset["name"]
                if (name not in digests or name in found or asset["state"] != "uploaded"
                        or asset["digest"] != "sha256:" + digests[name]):
                    raise SystemExit("Unexpected or mismatching release asset: " + name)
                found.add(name)
        return found

    missing = sorted(digests.keys() - verified_names())
    if missing:
        if not release["draft"]:
            raise SystemExit("Published release is missing verified assets")
        release_command("upload", tag, *(str(directory / name) for name in missing))
    if verified_names() != digests.keys():
        raise SystemExit("GitHub has not confirmed all ten release asset digests")
    if release["draft"]:
        if tag_commit() != commit:
            raise SystemExit("The tag moved while staging release assets")
        release_command("edit", tag, "--draft=false")
    published = api(f"releases/{release['id']}")
    if published["draft"] or published["prerelease"] or published["tag_name"] != tag:
        raise SystemExit("GitHub has not confirmed publication of the verified release")
    print("Verified published assets:", published["html_url"])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("main")
    current = commands.add_parser("current")
    current.add_argument("--active-check", required=True, type=int)
    current.add_argument("--expected-tag-commit")
    release = commands.add_parser("publish")
    release.add_argument("directory", type=Path)
    release.add_argument("commit")
    args = parser.parse_args()
    if args.command == "main":
        select_main()
    elif args.command == "publish":
        publish(args.directory, args.commit)
    else:
        if args.expected_tag_commit and args.expected_tag_commit != tag_commit():
            raise SystemExit("The tag no longer matches the verified main artifact")
        check_suite(api("actions/runs/" + os.environ["GITHUB_RUN_ID"]), args.active_check)


if __name__ == "__main__":
    main()
