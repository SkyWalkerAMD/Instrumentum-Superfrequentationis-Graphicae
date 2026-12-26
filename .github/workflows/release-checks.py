"""Bind a release to successful, annotation-free Actions checks for its exact commit."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import time
from urllib.parse import quote


def api(path, paginate=False, *, method="GET", body=None):
    args = ["gh", "api"]
    if paginate:
        args.extend(["--paginate", "--slurp"])
    data = None
    if body is not None:
        args.extend(["--method", method, "--header", "Content-Type: application/json", "--input", "-"])
        data = json.dumps(body).encode("utf-8")
    args.append(f"repos/{os.environ['GITHUB_REPOSITORY']}/{path}")
    return json.loads(subprocess.check_output(args, input=data))


def paginated_items(pages, item_key, run_url):
    if not isinstance(pages, list) or not pages:
        raise SystemExit("GitHub did not return the expected check suite for " + run_url)
    totals = []
    items = []
    for page in pages:
        if not isinstance(page, dict):
            raise SystemExit("GitHub did not return the expected check suite for " + run_url)
        total = page.get("total_count")
        page_items = page.get(item_key)
        if type(total) is not int or total < 0 or not isinstance(page_items, list):
            raise SystemExit("GitHub did not return the expected check suite for " + run_url)
        totals.append(total)
        items.extend(page_items)
    if len(set(totals)) != 1 or len(items) != totals[0]:
        raise SystemExit("GitHub did not return the expected check suite for " + run_url)
    return items


def check_suite(run, active_check=None):
    run_url = run["html_url"]
    pages = api(f"check-suites/{run['check_suite_id']}/check-runs?filter=all&per_page=100", paginate=True)
    checks = paginated_items(pages, "check_runs", run_url)
    ids = {check["id"] for check in checks}
    job_pages = api(f"actions/runs/{run['id']}/jobs?filter=latest&per_page=100", paginate=True)
    jobs = paginated_items(job_pages, "jobs", run_url)
    job_checks = {int(job["check_run_url"].rsplit("/", 1)[1]) for job in jobs}
    all_job_pages = api(f"actions/runs/{run['id']}/jobs?filter=all&per_page=100", paginate=True)
    all_jobs = paginated_items(all_job_pages, "jobs", run_url)
    all_run_job_checks = {int(job["check_run_url"].rsplit("/", 1)[1]) for job in all_jobs}
    if (not job_checks or len(job_checks) != len(jobs) or len(all_run_job_checks) != len(all_jobs)
            or not job_checks <= all_run_job_checks
            or not all_run_job_checks <= ids
            or len(ids) != len(checks)
            or (active_check is not None and (active_check not in job_checks or len(job_checks) < 2))):
        raise SystemExit("GitHub did not return the expected check suite for " + run_url)
    # Only skip check-runs strictly belonging to superseded prior attempts of
    # THIS exact workflow run. Every latest job, any sibling Actions workflow
    # in the same check suite, and any non-Actions check-run remain enforced.
    superseded_run_checks = all_run_job_checks - job_checks
    for check in checks:
        if check["id"] in superseded_run_checks:
            state = (check["status"], check["conclusion"])
            print(f"Skipping superseded prior-attempt check {check['name']} (id={check['id']}): {state}")
            continue
        state = (check["status"], check["conclusion"])
        expected = ("in_progress", None) if check["id"] == active_check else ("completed", "success")
        annotations = check["output"]["annotations_count"]
        print(f"{check['name']}: {state}, annotations={annotations}")
        if state != expected or type(annotations) is not int or annotations != 0:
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

    accepted_targets = {commit}

    def validate_release(record, expected_id=None, expected_draft=None, check_target=True):
        release_id = record.get("id")
        if type(release_id) is not int or release_id <= 0 or (expected_id is not None and release_id != expected_id):
            raise SystemExit("GitHub returned an unexpected release ID")
        target = record.get("target_commitish")
        if record.get("tag_name") != tag or not isinstance(target, str) or not target or (check_target and target not in accepted_targets):
            raise SystemExit(f"Release {release_id} does not target {tag} at {commit}")
        if (record.get("prerelease") is not False or type(record.get("draft")) is not bool
                or (expected_draft is not None and record["draft"] != expected_draft)):
            raise SystemExit(f"Release {release_id} has an unexpected draft or prerelease state")
        return release_id

    pages = api("releases?per_page=100", paginate=True)
    matches = [record for page in pages for record in page if record["tag_name"] == tag]
    if len(matches) > 1:
        raise SystemExit("Multiple releases refer to the same tag")
    if matches:
        release_id = validate_release(matches[0], check_target=False)
        release = api(f"releases/{release_id}")
        validate_release(release, release_id, check_target=False)
    else:
        release = api("releases", method="POST", body={
            "tag_name": tag, "target_commitish": commit, "name": "ISG " + tag,
            "draft": True, "prerelease": False, "generate_release_notes": True,
        })
        release_id = validate_release(release, expected_draft=True)
    endpoint = f"releases/{release_id}"
    upload_url = release["upload_url"].partition("{")[0]
    if upload_url != f"https://uploads.github.com/repos/{os.environ['GITHUB_REPOSITORY']}/{endpoint}/assets":
        raise SystemExit(f"Unexpected upload URL for release {release_id}")

    def verify_asset(asset, expected_name):
        if (expected_name not in digests or asset.get("name") != expected_name or asset.get("state") != "uploaded"
                or asset.get("digest") != "sha256:" + digests[expected_name]):
            raise SystemExit("Unexpected or mismatching release asset: " + str(expected_name))

    def verified_names():
        found = set()
        for page in api(endpoint + "/assets?per_page=100", paginate=True):
            for asset in page:
                name = asset["name"]
                verify_asset(asset, name)
                if name in found:
                    raise SystemExit("Repeated release asset: " + name)
                found.add(name)
        return found

    present = verified_names()
    hint = release["target_commitish"]
    if hint != commit:
        # For an existing Git tag this field is a creation hint. Only adopt an empty
        # Actions draft or resume one already bound to this exact asset manifest.
        author = release.get("author", {})
        if (not matches or (author.get("login"), author.get("type")) != ("github-actions[bot]", "Bot")
                or (present and "SHA256SUMS" not in present) or (not release["draft"] and present != digests.keys())
                or tag_commit() != commit):
            raise SystemExit(f"Cannot bind release {release_id} with target hint {hint} to {tag} at {commit}")
        accepted_targets.add(hint)
        print(f"Release {release_id} has target hint {hint}. Verified annotated tag {tag} at {commit} and {len(present)} matching assets.")
    missing = sorted(digests.keys() - present)
    if missing:
        if not release["draft"]:
            raise SystemExit("Published release is missing verified assets")
        for name in missing:
            args = ["gh", "api", "--method", "POST", "--header", "Content-Type: application/octet-stream",
                    "--input", str(directory / name), upload_url + "?name=" + quote(name, safe="")]
            verify_asset(json.loads(subprocess.check_output(args)), name)
    for delay in (0, 1, 2, 4, 8, 16):
        if delay:
            time.sleep(delay)
        if verified_names() == digests.keys():
            break
    else:
        raise SystemExit("GitHub has not confirmed all ten release asset digests")
    if tag_commit() != commit:
        raise SystemExit("The tag moved while staging release assets")
    published = api(endpoint)
    validate_release(published, release_id)
    if published["draft"]:
        published = api(endpoint, method="PATCH", body={"draft": False})
    validate_release(published, release_id, expected_draft=False)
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
