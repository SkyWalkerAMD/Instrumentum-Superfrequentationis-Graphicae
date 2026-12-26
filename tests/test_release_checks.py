#!/usr/bin/env python3
"""Offline mocked unit and mutation test suite for .github/workflows/release-checks.py."""

import contextlib
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock


REPO_ROOT = Path(__file__).resolve().parents[1]
SCRIPT = REPO_ROOT / ".github" / "workflows" / "release-checks.py"
REPO_NAME = "SkyWalkerAMD-org/Instrumentum-Superfrequentationis-Graphicae"
COMMIT = "f94bf1b210a7b0d8f472d149302e4654ff0a2f6f"
TAG = "v0.5.0"
TAG_OBJ_SHA = "1111111111111111111111111111111111111111"


def load_release_checks():
    spec = importlib.util.spec_from_file_location("test_isg_release_checks", str(SCRIPT))
    if spec is None or spec.loader is None:
        raise ImportError("cannot load " + str(SCRIPT))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def make_check(check_id, name, status="completed", conclusion="success",
               annotations=0, app_slug="github-actions", run_id=1000, html_url=None):
    url = html_url or "https://github.com/{}/actions/runs/{}/job/{}".format(REPO_NAME, run_id, check_id)
    record = {
        "id": check_id,
        "name": name,
        "status": status,
        "conclusion": conclusion,
        "html_url": url,
        "details_url": url,
        "output": {"annotations_count": annotations},
    }
    if app_slug is not None:
        record["app"] = {"slug": app_slug}
    return record


def make_job(check_id, name="job"):
    return {
        "id": check_id,
        "name": name,
        "check_run_url": "https://api.github.com/repos/{}/check-runs/{}".format(REPO_NAME, check_id),
    }


def build_release_assets(directory, version="0.5.0"):
    directory = Path(directory)
    names = ["isg-{}-src.tar.gz".format(version)]
    for pkg in ("isg", "isg-gui"):
        names.append("{}-{}-1.el8.x86_64.rpm".format(pkg, version))
        for major in (22, 24, 26):
            names.append("{}_{}-1_ubuntu{}.04_amd64.deb".format(pkg, version, major))
    digests = {}
    for name in sorted(names):
        payload = ("asset:{}:{}".format(version, name)).encode("ascii")
        (directory / name).write_bytes(payload)
        digests[name] = hashlib.sha256(payload).hexdigest()
    manifest = "".join("{}  {}\n".format(digests[name], name) for name in sorted(names)).encode("ascii")
    (directory / "SHA256SUMS").write_bytes(manifest)
    digests["SHA256SUMS"] = hashlib.sha256(manifest).hexdigest()
    return digests


class ReleaseChecksTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.mod = load_release_checks()

    def _base_env(self, **overrides):
        env = {
            "GITHUB_REPOSITORY": REPO_NAME,
            "GITHUB_REF_NAME": TAG,
            "GITHUB_REF_TYPE": "tag",
            "GITHUB_RUN_ID": "9001",
        }
        env.update(overrides)
        return env

    def _tag_api_routes(self, tag=TAG, commit=COMMIT, run_id="9001",
                        ref_type="tag", ann_tag=None, ann_obj_type="commit",
                        run_event="push", run_branch=None, run_sha=None):
        return {
            "git/ref/tags/" + tag: {"object": {"type": ref_type, "sha": TAG_OBJ_SHA}},
            "git/tags/" + TAG_OBJ_SHA: {
                "tag": tag if ann_tag is None else ann_tag,
                "object": {"type": ann_obj_type, "sha": commit},
            },
            "actions/runs/" + str(run_id): {
                "id": int(run_id),
                "event": run_event,
                "head_branch": tag if run_branch is None else run_branch,
                "head_sha": commit if run_sha is None else run_sha,
                "check_suite_id": 777,
                "html_url": "https://github.com/{}/actions/runs/{}".format(REPO_NAME, run_id),
            },
        }

    def test_api_invokes_gh_with_expected_flags(self):
        with mock.patch.dict(os.environ, self._base_env()), \
             mock.patch.object(self.mod.subprocess, "check_output", return_value=b'[{"ok": true}]') as mock_co:
            result = self.mod.api("releases?per_page=100", paginate=True)
            self.assertEqual(result, [{"ok": True}])
            args = mock_co.call_args[0][0]
            self.assertEqual(args, [
                "gh", "api", "--paginate", "--slurp",
                "repos/{}/releases?per_page=100".format(REPO_NAME),
            ])

        with mock.patch.dict(os.environ, self._base_env()), \
             mock.patch.object(self.mod.subprocess, "check_output", return_value=b'{"id": 1}') as mock_co:
            result = self.mod.api("releases", method="POST", body={"draft": True})
            self.assertEqual(result, {"id": 1})
            args = mock_co.call_args[0][0]
            self.assertIn("--method", args)
            self.assertIn("POST", args)
            self.assertEqual(json.loads(mock_co.call_args[1]["input"].decode("utf-8")), {"draft": True})

    def test_tag_commit_valid_and_rejections(self):
        routes = self._tag_api_routes()
        with mock.patch.dict(os.environ, self._base_env()), \
             mock.patch.object(self.mod, "api", side_effect=lambda p, **kw: routes[p]):
            self.assertEqual(self.mod.tag_commit(), COMMIT)

        # Reject non-version tag or non-tag ref type.
        for bad_env in (
            {"GITHUB_REF_NAME": "v0.5.0-rc1"},
            {"GITHUB_REF_NAME": "0.5.0"},
            {"GITHUB_REF_TYPE": "branch"},
        ):
            with mock.patch.dict(os.environ, self._base_env(**bad_env)):
                with self.assertRaises(SystemExit) as ctx:
                    self.mod.tag_commit()
                self.assertIn("Expected a version tag", str(ctx.exception))

        # Reject lightweight tag.
        lightweight = self._tag_api_routes(ref_type="commit")
        with mock.patch.dict(os.environ, self._base_env()), \
             mock.patch.object(self.mod, "api", side_effect=lambda p, **kw: lightweight[p]):
            with self.assertRaises(SystemExit) as ctx:
                self.mod.tag_commit()
            self.assertIn("annotated release tag", str(ctx.exception))

        # Reject tag pointing to another tag or mismatched tag name.
        nested = self._tag_api_routes(ann_obj_type="tag")
        with mock.patch.dict(os.environ, self._base_env()), \
             mock.patch.object(self.mod, "api", side_effect=lambda p, **kw: nested[p]):
            with self.assertRaises(SystemExit) as ctx:
                self.mod.tag_commit()
            self.assertIn("pointing directly to a commit", str(ctx.exception))

        # Reject moved tag (run head_sha differs from current tag commit).
        moved = self._tag_api_routes(run_sha="0" * 40)
        with mock.patch.dict(os.environ, self._base_env()), \
             mock.patch.object(self.mod, "api", side_effect=lambda p, **kw: moved[p]):
            with self.assertRaises(SystemExit) as ctx:
                self.mod.tag_commit()
            self.assertIn("tag has moved", str(ctx.exception))

    def test_check_suite_failed_attempt_followed_by_green_rerun_passes(self):
        run = {
            "id": 5000,
            "check_suite_id": 888,
            "html_url": "https://github.com/{}/actions/runs/5000".format(REPO_NAME),
        }
        # Attempt 1 failed (id=101, annotations=2) on THIS exact run (id=5000);
        # Attempt 2 re-ran and passed (id=201); active publish check is 203;
        # plus a green third-party non-Actions check (id=301).
        all_checks = [
            make_check(101, "distro (rocky8)", status="completed", conclusion="failure", annotations=2, run_id=5000),
            make_check(102, "rust", status="completed", conclusion="success", annotations=0, run_id=5000),
            make_check(201, "distro (rocky8)", status="completed", conclusion="success", annotations=0, run_id=5000),
            make_check(203, "publish", status="in_progress", conclusion=None, annotations=0, run_id=5000),
            make_check(301, "external-policy", status="completed", conclusion="success",
                       annotations=0, app_slug="external-ci", html_url="https://ci.example/301"),
        ]
        latest_jobs = [make_job(102, "rust"), make_job(201, "distro (rocky8)"), make_job(203, "publish")]
        all_run_jobs = [make_job(101, "distro (rocky8)")] + latest_jobs

        def fake_api(path, paginate=False, **kw):
            if path == "check-suites/888/check-runs?filter=all&per_page=100":
                return [
                    {"total_count": len(all_checks), "check_runs": all_checks[:3]},
                    {"total_count": len(all_checks), "check_runs": all_checks[3:]},
                ]
            if path == "actions/runs/5000/jobs?filter=latest&per_page=100":
                return [{"total_count": len(latest_jobs), "jobs": latest_jobs}]
            if path == "actions/runs/5000/jobs?filter=all&per_page=100":
                return [
                    {"total_count": len(all_run_jobs), "jobs": all_run_jobs[:2]},
                    {"total_count": len(all_run_jobs), "jobs": all_run_jobs[2:]},
                ]
            raise AssertionError("unexpected api call: " + path)

        out = io.StringIO()
        with contextlib.redirect_stdout(out), \
             mock.patch.object(self.mod, "api", side_effect=fake_api):
            self.mod.check_suite(run, active_check=203)
        self.assertIn("Skipping superseded prior-attempt check distro (rocky8) (id=101)", out.getvalue())
        self.assertIn("external-policy: ('completed', 'success'), annotations=0", out.getvalue())

    def test_check_suite_rejects_sibling_workflow_and_url_spoof(self):
        run = {
            "id": 5000,
            "check_suite_id": 888,
            "html_url": "https://github.com/{}/actions/runs/5000".format(REPO_NAME),
        }
        latest_jobs = [make_job(10, "rust"), make_job(11, "distro")]
        all_run_jobs = list(latest_jobs)

        def run_with_extra(extra_check):
            checks = [make_check(10, "rust", run_id=5000), make_check(11, "distro", run_id=5000), extra_check]

            def fake_api(path, paginate=False, **kw):
                if path == "check-suites/888/check-runs?filter=all&per_page=100":
                    return [{"total_count": len(checks), "check_runs": checks}]
                if path == "actions/runs/5000/jobs?filter=latest&per_page=100":
                    return [{"total_count": len(latest_jobs), "jobs": latest_jobs}]
                if path == "actions/runs/5000/jobs?filter=all&per_page=100":
                    return [{"total_count": len(all_run_jobs), "jobs": all_run_jobs}]
                raise AssertionError("unexpected api call: " + path)

            with contextlib.redirect_stdout(io.StringIO()), \
                 mock.patch.object(self.mod, "api", side_effect=fake_api):
                self.mod.check_suite(run)

        # (a) Failing sibling Actions workflow in the same check_suite_id MUST fail closed.
        sibling_failed = make_check(
            401, "other-workflow", conclusion="failure", app_slug="github-actions", run_id=6000
        )
        with self.assertRaises(SystemExit) as ctx:
            run_with_extra(sibling_failed)
        self.assertIn("did not pass the release gate", str(ctx.exception))

        # (b) Sibling Actions workflow with non-zero annotations MUST fail closed.
        sibling_annotated = make_check(
            402, "other-workflow", conclusion="success", annotations=1, app_slug="github-actions", run_id=6000
        )
        with self.assertRaises(SystemExit) as ctx:
            run_with_extra(sibling_annotated)
        self.assertIn("did not pass the release gate", str(ctx.exception))

        # (c) app-less check spoofing /actions/runs/5000/job/... in URL MUST fail closed.
        url_spoof = make_check(
            403, "spoofed-check", conclusion="failure", app_slug=None,
            html_url="https://github.com/{}/actions/runs/5000/job/403".format(REPO_NAME),
        )
        with self.assertRaises(SystemExit) as ctx:
            run_with_extra(url_spoof)
        self.assertIn("did not pass the release gate", str(ctx.exception))

    def test_check_suite_rejects_invalid_or_inconsistent_pagination_total_count(self):
        run = {
            "id": 5000,
            "check_suite_id": 888,
            "html_url": "https://github.com/{}/actions/runs/5000".format(REPO_NAME),
        }
        c10, c11 = make_check(10, "rust", run_id=5000), make_check(11, "distro", run_id=5000)
        j10, j11 = make_job(10, "rust"), make_job(11, "distro")
        ok_check_pages = [{"total_count": 2, "check_runs": [c10, c11]}]
        ok_job_pages = [{"total_count": 2, "jobs": [j10, j11]}]

        def run_raw(check_pages, latest_job_pages, all_job_pages):
            def fake_api(path, paginate=False, **kw):
                if path == "check-suites/888/check-runs?filter=all&per_page=100":
                    return check_pages
                if path == "actions/runs/5000/jobs?filter=latest&per_page=100":
                    return latest_job_pages
                if path == "actions/runs/5000/jobs?filter=all&per_page=100":
                    return all_job_pages
                raise AssertionError("unexpected api call: " + path)

            with contextlib.redirect_stdout(io.StringIO()), \
                 mock.patch.object(self.mod, "api", side_effect=fake_api):
                self.mod.check_suite(run)

        bad_cases = (
            # Missing total_count on latest jobs / all jobs / check-runs.
            ([{"check_runs": [c10, c11]}], ok_job_pages, ok_job_pages),
            (ok_check_pages, [{"jobs": [j10, j11]}], ok_job_pages),
            (ok_check_pages, ok_job_pages, [{"jobs": [j10, j11]}]),
            # None / bool / string total_count (bool is subclass of int in Python!).
            ([{"total_count": None, "check_runs": [c10, c11]}], ok_job_pages, ok_job_pages),
            (ok_check_pages, [{"total_count": True, "jobs": [j10]}], [{"total_count": 1, "jobs": [j10]}]),
            (ok_check_pages, ok_job_pages, [{"total_count": "2", "jobs": [j10, j11]}]),
            # Cross-page total_count disagreement across pages, job_pages, and all_job_pages.
            ([{"total_count": 2, "check_runs": [c10]}, {"total_count": 3, "check_runs": [c11]}],
             ok_job_pages, ok_job_pages),
            (ok_check_pages,
             [{"total_count": 2, "jobs": [j10]}, {"total_count": 3, "jobs": [j11]}],
             ok_job_pages),
            (ok_check_pages,
             ok_job_pages,
             [{"total_count": 2, "jobs": [j10]}, {"total_count": 3, "jobs": [j11]}]),
            # latest jobs not a subset of all run jobs.
            (ok_check_pages, ok_job_pages, [{"total_count": 1, "jobs": [j10]}]),
            # all run jobs referencing a check absent from check-suite.
            (ok_check_pages, ok_job_pages, [{"total_count": 3, "jobs": [j10, j11, make_job(12)]}]),
        )
        for check_pages, latest_job_pages, all_job_pages in bad_cases:
            with self.assertRaises(SystemExit) as ctx:
                run_raw(check_pages, latest_job_pages, all_job_pages)
            self.assertIn("expected check suite", str(ctx.exception))

    def test_check_suite_strict_rejections(self):
        run = {
            "id": 5000,
            "check_suite_id": 888,
            "html_url": "https://github.com/{}/actions/runs/5000".format(REPO_NAME),
        }

        def run_suite(checks, jobs, all_jobs=None, active_check=None, total_count=None):
            tc = len(checks) if total_count is None else total_count
            full_jobs = jobs if all_jobs is None else all_jobs

            def fake_api(path, paginate=False, **kw):
                if path.startswith("check-suites/"):
                    return [{"total_count": tc, "check_runs": checks}]
                if path.endswith("jobs?filter=latest&per_page=100"):
                    return [{"total_count": len(jobs), "jobs": jobs}]
                if path.endswith("jobs?filter=all&per_page=100"):
                    return [{"total_count": len(full_jobs), "jobs": full_jobs}]
                raise AssertionError("unexpected api call: " + path)

            with contextlib.redirect_stdout(io.StringIO()), \
                 mock.patch.object(self.mod, "api", side_effect=fake_api):
                self.mod.check_suite(run, active_check=active_check)

        # 1. Failed latest job fails closed.
        with self.assertRaises(SystemExit) as ctx:
            run_suite(
                [make_check(10, "rust"), make_check(11, "distro", conclusion="failure")],
                [make_job(10), make_job(11)],
            )
        self.assertIn("did not pass the release gate", str(ctx.exception))

        # 2. Non-zero annotation on a completed latest job fails closed.
        with self.assertRaises(SystemExit) as ctx:
            run_suite(
                [make_check(10, "rust", annotations=1), make_check(11, "distro")],
                [make_job(10), make_job(11)],
            )
        self.assertIn("did not pass the release gate", str(ctx.exception))

        # 3. Non-zero annotation on active_check itself fails closed.
        with self.assertRaises(SystemExit) as ctx:
            run_suite(
                [make_check(10, "rust"), make_check(11, "publish", status="in_progress", conclusion=None, annotations=1)],
                [make_job(10), make_job(11)],
                active_check=11,
            )
        self.assertIn("did not pass the release gate", str(ctx.exception))

        # 4. Failing non-Actions check-run in the suite fails closed (even if details_url tries to spoof).
        with self.assertRaises(SystemExit) as ctx:
            run_suite(
                [
                    make_check(10, "rust"),
                    make_check(11, "distro"),
                    make_check(99, "third-party", conclusion="failure", app_slug="third-party-app",
                               html_url="https://github.com/o/r/actions/runs/5000/job/99"),
                ],
                [make_job(10), make_job(11)],
            )
        self.assertIn("did not pass the release gate", str(ctx.exception))

        # 5. Non-Actions check-run with non-zero annotations fails closed.
        with self.assertRaises(SystemExit) as ctx:
            run_suite(
                [
                    make_check(10, "rust"),
                    make_check(99, "third-party", annotations=1, app_slug="third-party-app",
                               html_url="https://ci.example/99"),
                ],
                [make_job(10)],
            )
        self.assertIn("did not pass the release gate", str(ctx.exception))

        # 6. Missing check (latest job absent from suite) or total_count mismatch fails closed.
        with self.assertRaises(SystemExit) as ctx:
            run_suite([make_check(10, "rust")], [make_job(10), make_job(11)])
        self.assertIn("expected check suite", str(ctx.exception))

        with self.assertRaises(SystemExit) as ctx:
            run_suite([make_check(10, "rust"), make_check(11, "distro")],
                      [make_job(10), make_job(11)], total_count=3)
        self.assertIn("expected check suite", str(ctx.exception))

        # 7. Superseded Attempt-1 ID passed as active_check fails closed.
        with self.assertRaises(SystemExit) as ctx:
            run_suite(
                [
                    make_check(10, "rust"),
                    make_check(11, "publish", status="in_progress", conclusion=None),
                    make_check(12, "publish", status="completed", conclusion="success"),
                ],
                [make_job(10), make_job(12)],
                all_jobs=[make_job(10), make_job(11), make_job(12)],
                active_check=11,
            )
        self.assertIn("expected check suite", str(ctx.exception))

        # 8. Single latest job with active_check fails even if superseded checks exist.
        with self.assertRaises(SystemExit) as ctx:
            run_suite(
                [
                    make_check(10, "publish", status="completed", conclusion="failure"),
                    make_check(11, "publish", status="in_progress", conclusion=None),
                ],
                [make_job(11)],
                all_jobs=[make_job(10), make_job(11)],
                active_check=11,
            )
        self.assertIn("expected check suite", str(ctx.exception))

    def test_select_main_writes_output_and_rejects_bad_artifacts(self):
        main_run = {
            "id": 7001,
            "check_suite_id": 999,
            "head_branch": "main",
            "event": "push",
            "head_sha": COMMIT,
            "status": "completed",
            "conclusion": "success",
            "head_repository": {"full_name": REPO_NAME},
            "html_url": "https://github.com/{}/actions/runs/7001".format(REPO_NAME),
        }
        routes = self._tag_api_routes()
        routes["actions/workflows/linux.yml/runs?branch=main&event=push&head_sha={}&per_page=1".format(COMMIT)] = {
            "workflow_runs": [main_run]
        }
        routes["check-suites/999/check-runs?filter=all&per_page=100"] = [{
            "total_count": 3,
            "check_runs": [
                make_check(1, "rocky-build", conclusion="failure", annotations=1, run_id=7001),
                make_check(2, "rust", run_id=7001),
                make_check(3, "rocky-build", run_id=7001),
            ],
        }]
        routes["actions/runs/7001/jobs?filter=latest&per_page=100"] = [{
            "total_count": 2,
            "jobs": [make_job(2, "rust"), make_job(3, "rocky-build")],
        }]
        routes["actions/runs/7001/jobs?filter=all&per_page=100"] = [{
            "total_count": 3,
            "jobs": [make_job(1, "rocky-build"), make_job(2, "rust"), make_job(3, "rocky-build")],
        }]
        routes["actions/runs/7001/artifacts?name=rocky8-release-and-rpm&per_page=100"] = {
            "artifacts": [{"id": 4444, "name": "rocky8-release-and-rpm", "expired": False, "size_in_bytes": 1024}]
        }

        with tempfile.TemporaryDirectory() as tmp:
            gh_out = Path(tmp) / "gh_output.txt"
            with mock.patch.dict(os.environ, self._base_env(GITHUB_OUTPUT=str(gh_out))), \
                 contextlib.redirect_stdout(io.StringIO()), \
                 mock.patch.object(self.mod, "api", side_effect=lambda p, **kw: routes[p]):
                self.mod.select_main()
            text = gh_out.read_text(encoding="utf-8")
            self.assertIn("run=7001\n", text)
            self.assertIn("artifact=4444\n", text)
            self.assertIn("commit=" + COMMIT + "\n", text)

            # Expired artifact fails closed.
            routes["actions/runs/7001/artifacts?name=rocky8-release-and-rpm&per_page=100"] = {
                "artifacts": [{"id": 4444, "name": "rocky8-release-and-rpm", "expired": True, "size_in_bytes": 1024}]
            }
            with mock.patch.dict(os.environ, self._base_env(GITHUB_OUTPUT=str(gh_out))), \
                 contextlib.redirect_stdout(io.StringIO()), \
                 mock.patch.object(self.mod, "api", side_effect=lambda p, **kw: routes[p]):
                with self.assertRaises(SystemExit) as ctx:
                    self.mod.select_main()
                self.assertIn("unexpired Rocky build artifact", str(ctx.exception))

    def test_publish_create_draft_and_adopt_draft_v050(self):
        upload_base = "https://uploads.github.com/repos/{}/releases/55/assets".format(REPO_NAME)

        # Case A: create new draft, upload all 10 assets, verify digests, publish.
        with tempfile.TemporaryDirectory() as tmp:
            asset_dir = Path(tmp) / "assets"
            asset_dir.mkdir()
            digests = build_release_assets(asset_dir, "0.5.0")
            uploaded = {}
            release_state = {
                "id": 55, "tag_name": TAG, "target_commitish": COMMIT,
                "draft": True, "prerelease": False,
                "upload_url": upload_base + "{?name,label}",
                "html_url": "https://github.com/{}/releases/tag/{}".format(REPO_NAME, TAG),
            }
            tag_routes = self._tag_api_routes()
            calls = []

            def fake_api(path, paginate=False, *, method="GET", body=None):
                calls.append((method, path))
                if path in tag_routes:
                    return tag_routes[path]
                if path == "releases?per_page=100":
                    return [[]]
                if path == "releases" and method == "POST":
                    self.assertEqual(body["tag_name"], TAG)
                    self.assertEqual(body["target_commitish"], COMMIT)
                    self.assertTrue(body["draft"])
                    return dict(release_state)
                if path == "releases/55/assets?per_page=100":
                    return [[
                        {"name": n, "state": "uploaded", "digest": "sha256:" + d}
                        for n, d in sorted(uploaded.items())
                    ]]
                if path == "releases/55" and method == "GET":
                    return dict(release_state)
                if path == "releases/55" and method == "PATCH":
                    self.assertEqual(body, {"draft": False})
                    release_state["draft"] = False
                    return dict(release_state)
                raise AssertionError("unexpected api: {} {}".format(method, path))

            def fake_upload(cmd, **kw):
                url = cmd[-1]
                self.assertTrue(url.startswith(upload_base + "?name="))
                name = url.split("?name=", 1)[1]
                uploaded[name] = digests[name]
                return json.dumps({"name": name, "state": "uploaded", "digest": "sha256:" + digests[name]}).encode()

            with mock.patch.dict(os.environ, self._base_env()), \
                 contextlib.redirect_stdout(io.StringIO()), \
                 mock.patch.object(self.mod, "api", side_effect=fake_api), \
                 mock.patch.object(self.mod.subprocess, "check_output", side_effect=fake_upload), \
                 mock.patch.object(self.mod.time, "sleep"):
                self.mod.publish(asset_dir, COMMIT)

            self.assertEqual(set(uploaded.keys()), set(digests.keys()))
            self.assertEqual(len(uploaded), 10)
            self.assertFalse(release_state["draft"])
            self.assertIn(("PATCH", "releases/55"), calls)

        # Case B: adopt existing bot draft with target hint "main" and partial SHA256SUMS uploaded.
        with tempfile.TemporaryDirectory() as tmp:
            asset_dir = Path(tmp) / "assets"
            asset_dir.mkdir()
            digests = build_release_assets(asset_dir, "0.5.0")
            uploaded = {"SHA256SUMS": digests["SHA256SUMS"]}
            release_state = {
                "id": 55, "tag_name": TAG, "target_commitish": "main",
                "draft": True, "prerelease": False,
                "author": {"login": "github-actions[bot]", "type": "Bot"},
                "upload_url": upload_base + "{?name,label}",
                "html_url": "https://github.com/{}/releases/tag/{}".format(REPO_NAME, TAG),
            }
            tag_routes = self._tag_api_routes()

            def fake_api_adopt(path, paginate=False, *, method="GET", body=None):
                if path in tag_routes:
                    return tag_routes[path]
                if path == "releases?per_page=100":
                    return [[dict(release_state)]]
                if path == "releases/55/assets?per_page=100":
                    return [[
                        {"name": n, "state": "uploaded", "digest": "sha256:" + d}
                        for n, d in sorted(uploaded.items())
                    ]]
                if path == "releases/55" and method == "GET":
                    return dict(release_state)
                if path == "releases/55" and method == "PATCH":
                    release_state["draft"] = False
                    return dict(release_state)
                raise AssertionError("unexpected api: {} {}".format(method, path))

            upload_count = []

            def fake_upload_adopt(cmd, **kw):
                name = cmd[-1].split("?name=", 1)[1]
                upload_count.append(name)
                uploaded[name] = digests[name]
                return json.dumps({"name": name, "state": "uploaded", "digest": "sha256:" + digests[name]}).encode()

            with mock.patch.dict(os.environ, self._base_env()), \
                 contextlib.redirect_stdout(io.StringIO()), \
                 mock.patch.object(self.mod, "api", side_effect=fake_api_adopt), \
                 mock.patch.object(self.mod.subprocess, "check_output", side_effect=fake_upload_adopt), \
                 mock.patch.object(self.mod.time, "sleep"):
                self.mod.publish(asset_dir, COMMIT)

            # Only the 9 missing files were uploaded (SHA256SUMS was already present and verified).
            self.assertEqual(len(upload_count), 9)
            self.assertNotIn("SHA256SUMS", upload_count)
            self.assertFalse(release_state["draft"])

    def test_publish_rejects_digest_mismatch_moved_tag_and_untrusted_draft(self):
        upload_base = "https://uploads.github.com/repos/{}/releases/55/assets".format(REPO_NAME)

        # 1. Local SHA256SUMS mismatch fails before any API release mutation.
        with tempfile.TemporaryDirectory() as tmp:
            asset_dir = Path(tmp) / "assets"
            asset_dir.mkdir()
            build_release_assets(asset_dir, "0.5.0")
            (asset_dir / "isg-0.5.0-src.tar.gz").write_bytes(b"corrupted")
            routes = self._tag_api_routes()
            with mock.patch.dict(os.environ, self._base_env()), \
                 mock.patch.object(self.mod, "api", side_effect=lambda p, **kw: routes[p]):
                with self.assertRaises(SystemExit) as ctx:
                    self.mod.publish(asset_dir, COMMIT)
                self.assertIn("manifest differs from the measured assets", str(ctx.exception))

        # 2. Missing package in inventory fails closed.
        with tempfile.TemporaryDirectory() as tmp:
            asset_dir = Path(tmp) / "assets"
            asset_dir.mkdir()
            build_release_assets(asset_dir, "0.5.0")
            (asset_dir / "isg_0.5.0-1_ubuntu26.04_amd64.deb").unlink()
            routes = self._tag_api_routes()
            with mock.patch.dict(os.environ, self._base_env()), \
                 mock.patch.object(self.mod, "api", side_effect=lambda p, **kw: routes[p]):
                with self.assertRaises(SystemExit) as ctx:
                    self.mod.publish(asset_dir, COMMIT)
                self.assertIn("expected package and source inventory", str(ctx.exception))

        # 3. Server-side digest mismatch on uploaded asset fails closed.
        with tempfile.TemporaryDirectory() as tmp:
            asset_dir = Path(tmp) / "assets"
            asset_dir.mkdir()
            build_release_assets(asset_dir, "0.5.0")
            routes = self._tag_api_routes()
            draft = {
                "id": 55, "tag_name": TAG, "target_commitish": COMMIT,
                "draft": True, "prerelease": False,
                "upload_url": upload_base + "{?name,label}",
            }

            def fake_api_bad_digest(path, paginate=False, *, method="GET", body=None):
                if path in routes:
                    return routes[path]
                if path == "releases?per_page=100":
                    return [[]]
                if path == "releases" and method == "POST":
                    return draft
                if path == "releases/55/assets?per_page=100":
                    return [[]]
                raise AssertionError("unexpected api: " + path)

            def fake_bad_upload(cmd, **kw):
                name = cmd[-1].split("?name=", 1)[1]
                return json.dumps({"name": name, "state": "uploaded", "digest": "sha256:" + ("0" * 64)}).encode()

            with mock.patch.dict(os.environ, self._base_env()), \
                 mock.patch.object(self.mod, "api", side_effect=fake_api_bad_digest), \
                 mock.patch.object(self.mod.subprocess, "check_output", side_effect=fake_bad_upload):
                with self.assertRaises(SystemExit) as ctx:
                    self.mod.publish(asset_dir, COMMIT)
                self.assertIn("Unexpected or mismatching release asset", str(ctx.exception))

        # 4. Tag moves mid-publish (after uploads, before PATCH draft=False) -> fails closed!
        with tempfile.TemporaryDirectory() as tmp:
            asset_dir = Path(tmp) / "assets"
            asset_dir.mkdir()
            digests = build_release_assets(asset_dir, "0.5.0")
            uploaded = {}
            tag_check_calls = [0]
            draft = {
                "id": 55, "tag_name": TAG, "target_commitish": COMMIT,
                "draft": True, "prerelease": False,
                "upload_url": upload_base + "{?name,label}",
            }

            def fake_tag_commit():
                tag_check_calls[0] += 1
                return COMMIT if tag_check_calls[0] == 1 else ("b" * 40)

            def fake_api_moved(path, paginate=False, *, method="GET", body=None):
                if path == "releases?per_page=100":
                    return [[]]
                if path == "releases" and method == "POST":
                    return draft
                if path == "releases/55/assets?per_page=100":
                    return [[{"name": n, "state": "uploaded", "digest": "sha256:" + d}
                             for n, d in sorted(uploaded.items())]]
                raise AssertionError("should not reach publish PATCH after tag moved: {} {}".format(method, path))

            def fake_upload_ok(cmd, **kw):
                name = cmd[-1].split("?name=", 1)[1]
                uploaded[name] = digests[name]
                return json.dumps({"name": name, "state": "uploaded", "digest": "sha256:" + digests[name]}).encode()

            with mock.patch.dict(os.environ, self._base_env()), \
                 mock.patch.object(self.mod, "tag_commit", side_effect=fake_tag_commit), \
                 mock.patch.object(self.mod, "api", side_effect=fake_api_moved), \
                 mock.patch.object(self.mod.subprocess, "check_output", side_effect=fake_upload_ok), \
                 mock.patch.object(self.mod.time, "sleep"):
                with self.assertRaises(SystemExit) as ctx:
                    self.mod.publish(asset_dir, COMMIT)
                self.assertIn("tag moved while staging", str(ctx.exception))

        # 5. Untrusted draft author with mismatched target_commitish cannot be adopted.
        with tempfile.TemporaryDirectory() as tmp:
            asset_dir = Path(tmp) / "assets"
            asset_dir.mkdir()
            build_release_assets(asset_dir, "0.5.0")
            routes = self._tag_api_routes()
            human_draft = {
                "id": 55, "tag_name": TAG, "target_commitish": "main",
                "draft": True, "prerelease": False,
                "author": {"login": "random-user", "type": "User"},
                "upload_url": upload_base + "{?name,label}",
            }

            def fake_api_untrusted(path, paginate=False, *, method="GET", body=None):
                if path in routes:
                    return routes[path]
                if path == "releases?per_page=100":
                    return [[human_draft]]
                if path == "releases/55":
                    return human_draft
                if path == "releases/55/assets?per_page=100":
                    return [[]]
                raise AssertionError("unexpected api: " + path)

            with mock.patch.dict(os.environ, self._base_env()), \
                 mock.patch.object(self.mod, "api", side_effect=fake_api_untrusted):
                with self.assertRaises(SystemExit) as ctx:
                    self.mod.publish(asset_dir, COMMIT)
                self.assertIn("Cannot bind release", str(ctx.exception))

    def test_main_current_rejects_moved_tag_commit(self):
        with mock.patch.dict(os.environ, self._base_env()), \
             mock.patch.object(self.mod, "tag_commit", return_value="deadbeef" * 5), \
             mock.patch.object(sys, "argv", [str(SCRIPT), "current", "--active-check", "10",
                                             "--expected-tag-commit", COMMIT]):
            with self.assertRaises(SystemExit) as ctx:
                self.mod.main()
            self.assertIn("no longer matches the verified main artifact", str(ctx.exception))


if __name__ == "__main__":
    unittest.main()
