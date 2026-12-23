import contextlib
import copy
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch
import zipfile
from datetime import datetime, timezone

SPEC = importlib.util.spec_from_file_location(
    "ci_validation", Path(__file__).resolve().parents[1] / "scripts/ci-validation.py")
ci = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(ci)


class ScopeTests(unittest.TestCase):
    def test_main_site_checks_are_delegated_only_when_pages_will_trigger(self):
        cases = ((["site/app/page.tsx"], set()),
                 ([".github/workflows/ci.yml"], {"rust", "site"}),
                 (["scripts/ci-validation.py"], {"rust", "site"}),
                 (["unknown-input"], {"rust", "site"}),
                 (["site/app/page.tsx", ".github/workflows/ci.yml"], {"rust"}),
                 (["README.md"], set()),
                 ([f"site/{i}.tsx" for i in range(3000)], set()),
                 ([f"site/{i}.tsx" for i in range(3001)], {"site"}),
                 (None, {"rust", "site"}))
        for paths, expected in cases:
            with self.subTest(paths=paths), patch.object(ci, "changed_paths", return_value=paths):
                self.assertEqual(ci.changed_scopes("a" * 40, "HEAD", event_name="push"), expected)
        with patch.object(ci, "changed_paths", return_value=["site/app/page.tsx"]):
            self.assertEqual(ci.changed_scopes("a" * 40, "HEAD", event_name="pull_request"), {"site"})

    def test_pages_routing_matches_the_actual_workflow_filter(self):
        workflow = (Path(__file__).resolve().parents[1] / ".github/workflows/pages.yml").read_text()
        block = workflow.split("    paths:\n", 1)[1].split("  workflow_dispatch:", 1)[0]
        actual = tuple(line.strip()[2:] for line in block.splitlines() if line.strip().startswith("- "))
        self.assertEqual(actual, ci.PAGES_PATHS)

    def test_documentation_and_release_metadata_do_not_need_rust(self):
        for path in ("README.md", "AGENTS.md", "docs/release/AUTOMATED_RELEASE.md",
                     ".github/pull_request_template.md", ".github/ISSUE_TEMPLATE/task.yml",
                     "updates/channels/stable.json", "updates/releases/1.3.2.json"):
            with self.subTest(path=path):
                self.assertEqual(ci.scopes(path), set())

    def test_runtime_security_policy_and_unknown_files_are_not_exempt(self):
        for path in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml", ".cargo/config.toml",
                     "src/main.rs", "tests/pasteboard_main.rs", "scripts/cloud-setup.sh",
                     "updates/public-key.txt", "models/manifests/gigaam-v3-rnnt-v1.json",
                     ".github/workflows/ci.yml", "scripts/ci-validation.py", "new/input.bin",
                     "docs/helper.py", "updates/schema.json"):
            with self.subTest(path=path):
                self.assertIn("rust", ci.scopes(path))

    def test_site_does_not_run_rust_but_ci_policy_checks_both(self):
        self.assertEqual(ci.scopes("site/package-lock.json"), {"site"})
        self.assertEqual(ci.scopes(".github/workflows/ci.yml"), {"rust", "site"})

    def test_fingerprint_includes_mode_name_contents_and_unknown_inputs(self):
        entry = ("src/main.rs", "100644", "blob", "a" * 40)
        baseline = ci.fingerprint([entry])
        for changed in (("src/renamed.rs", *entry[1:]),
                        (entry[0], "100755", *entry[2:]),
                        (*entry[:3], "b" * 40)):
            self.assertNotEqual(baseline, ci.fingerprint([changed]))
        self.assertNotEqual(baseline, ci.fingerprint([entry, ("unknown", *entry[1:])]))
        self.assertEqual(baseline, ci.fingerprint([entry, ("README.md", *entry[1:])]))

    def test_missing_base_and_force_dispatch_fail_closed(self):
        for base in (None, "", "0" * 40, "bad-ref"):
            self.assertEqual(ci.changed_scopes(base, "HEAD"), {"rust", "site"})
        self.assertEqual(ci.changed_scopes("a" * 40, "HEAD", force=True), {"rust", "site"})
        with patch.object(ci, "command", side_effect=subprocess.CalledProcessError(1, "git")):
            self.assertEqual(ci.changed_scopes("a" * 40, "HEAD"), {"rust", "site"})

    def test_real_git_metadata_followup_rename_delete_and_base_change(self):
        previous = Path.cwd()
        with tempfile.TemporaryDirectory() as directory:
            try:
                os.chdir(directory)
                ci.command("git", "init", "-q")

                def commit():
                    ci.command("git", "add", ".")
                    ci.command("git", "-c", "user.name=CI Test", "-c", "user.email=ci@example.invalid",
                               "commit", "-qm", "fixture")
                    return ci.command("git", "rev-parse", "HEAD").decode().strip()

                Path("Cargo.toml").write_text('version = "1.3.1"\n')
                Path("README.md").write_text("old\n")
                base = commit()
                Path("Cargo.toml").write_text('version = "1.3.2"\n')
                version = commit()
                original = ci.tree_fingerprint()
                Path("README.md").write_text("release notes\n")
                docs = commit()
                self.assertIn("rust", ci.changed_scopes(base, docs))
                self.assertEqual(ci.changed_scopes(version, docs), set())
                self.assertEqual(ci.tree_fingerprint(), original)
                Path("Cargo.toml").rename("docs.md")
                renamed = commit()
                self.assertIn("rust", ci.changed_scopes(docs, renamed))
                self.assertNotEqual(ci.tree_fingerprint(), original)
                Path("docs.md").unlink()
                deleted = commit()
                self.assertIn("rust", ci.changed_scopes(renamed, deleted))
                Path("src").mkdir()
                Path("src/base_change.rs").write_text("// merged base input\n")
                commit()
                self.assertNotEqual(ci.tree_fingerprint(), original)
            finally:
                os.chdir(previous)


class TargetedUiScopeTests(unittest.TestCase):
    BASE_MANIFEST = '[package]\nname = "fixture"\nversion = "1.0.0"\n'
    STANZAS = {
        name: f'\n[[test]]\nname = "{name}"\npath = "tests/{name}.rs"\n'
              'harness = false\nrequired-features = ["test-support"]\n'
        for name in ci.UI_TEST_STANZAS
    }

    @contextlib.contextmanager
    def repo(self, missing_test=None):
        previous = Path.cwd()
        with tempfile.TemporaryDirectory() as directory:
            try:
                os.chdir(directory)
                ci.command("git", "init", "-q")

                def write(path, content):
                    file = Path(path)
                    file.parent.mkdir(parents=True, exist_ok=True)
                    file.write_text(content)

                def commit():
                    ci.command("git", "add", "-A")
                    ci.command("git", "-c", "user.name=CI Test", "-c", "user.email=ci@example.invalid",
                               "commit", "-qm", "fixture")
                    return ci.command("git", "rev-parse", "HEAD").decode().strip()

                write("Cargo.toml", self.BASE_MANIFEST + "".join(
                    stanza for name, stanza in self.STANZAS.items() if name != missing_test))
                for path in ("src/menu/about.rs", "src/menu/update_window.rs", "src/menu.rs",
                             "src/updater_runtime.rs", "Cargo.lock", "README.md"):
                    write(path, "baseline\n")
                for name in self.STANZAS:
                    if name != missing_test:
                        write(f"tests/{name}.rs", "baseline\n")
                base = commit()
                yield base, write, commit
            finally:
                os.chdir(previous)

    @staticmethod
    def mode(base, head="HEAD", force=False):
        return ci.rust_validation_mode(base, head, ci.changed_paths(base, head), force)

    def test_known_small_ui_and_docs_only(self):
        with self.repo() as (base, write, commit):
            write("src/menu/about.rs", "changed\n")
            write("README.md", "docs\n")
            changed = commit()
            self.assertEqual(self.mode(base, changed), "ui")
            self.assertEqual(self.mode(base, changed, force=True), "full")
            self.assertEqual(self.mode(None, changed), "full")
        with self.repo() as (base, write, commit):
            write("README.md", "docs\n")
            self.assertEqual(self.mode(base, commit()), "none")

    def test_shared_security_dependency_unknown_and_mixed_paths_are_full(self):
        for path in ("src/menu.rs", "src/updater_runtime.rs", "Cargo.lock", "build.rs",
                     "rust-toolchain.toml", ".github/workflows/ci.yml", "scripts/ci-validation.py",
                     "models/manifests/gigaam-v4-rnnt-v1.json", "unknown.bin", "site/app/page.tsx",
                     "updates/channels/stable.json", "updates/public-key.txt"):
            with self.subTest(path=path), self.repo() as (base, write, commit):
                write("src/menu/update_window.rs", "small UI change\n")
                write(path, "other change\n")
                self.assertEqual(self.mode(base, commit()), "full")

    def test_large_ui_diff_goes_full(self):
        with self.repo() as (base, write, commit):
            write("src/menu/about.rs", "new\n" * (ci.MAX_UI_CHANGED_LINES + 1))
            self.assertEqual(self.mode(base, commit()), "full")

    def test_deletion_rename_new_unknown_and_changed_mode_go_full(self):
        for operation in ("delete", "rename", "mode", "symlink", "unregistered"):
            with self.subTest(operation=operation), self.repo() as (base, write, commit):
                file = Path("src/menu/about.rs")
                if operation == "delete":
                    file.unlink()
                elif operation == "rename":
                    file.rename("src/menu/new.rs")
                elif operation == "mode":
                    file.chmod(0o755)
                elif operation == "symlink":
                    file.unlink()
                    file.symlink_to("../menu.rs")
                else:
                    write("tests/new_ui.rs", "new unregistered test\n")
                self.assertEqual(self.mode(base, commit()), "full")

    def test_exact_new_registered_test_only_may_be_targeted(self):
        with self.repo(missing_test="updater_window_main") as (base, write, commit):
            write("tests/updater_window_main.rs", "native test\n")
            manifest = Path("Cargo.toml")
            manifest.write_text(manifest.read_text() + self.STANZAS["updater_window_main"])
            self.assertEqual(self.mode(base, commit()), "ui")

    def test_manifest_non_test_changes_unapproved_test_or_missing_file_go_full(self):
        for change in ("dependency", "version", "feature", "unapproved", "wrong_fixture",
                       "missing_file", "changed_existing", "removed_existing"):
            with self.subTest(change=change), self.repo(missing_test="updater_window_main") as (base, write, commit):
                manifest = Path("Cargo.toml")
                contents = manifest.read_text() + self.STANZAS["updater_window_main"]
                if change == "dependency":
                    contents += '\n[dependencies]\nfoo = "1"\n'
                elif change == "version":
                    contents = contents.replace('version = "1.0.0"', 'version = "1.0.1"')
                elif change == "feature":
                    contents += "\n[features]\nfoo = []\n"
                elif change == "unapproved":
                    contents += '\n[[test]]\nname = "unapproved"\npath = "tests/no.rs"\n'
                elif change == "wrong_fixture":
                    contents = contents.replace('path = "tests/updater_window_main.rs"', 'path = "tests/no.rs"')
                elif change == "changed_existing":
                    contents = contents.replace('harness = false', 'harness = true', 1)
                elif change == "removed_existing":
                    contents = contents.replace(self.STANZAS["about_menu_main"], "")
                if change != "missing_file":
                    write("tests/updater_window_main.rs", "test\n")
                manifest.write_text(contents)
                self.assertEqual(self.mode(base, commit()), "full")

    def test_manifest_only_formatting_or_test_addition_without_registration_goes_full(self):
        with self.repo() as (base, write, commit):
            manifest = Path("Cargo.toml")
            manifest.write_text(manifest.read_text() + "\n# Changed comment\n")
            self.assertEqual(self.mode(base, commit()), "full")
        with self.repo(missing_test="updater_window_main") as (base, write, commit):
            write("tests/updater_window_main.rs", "unregistered\n")
            self.assertEqual(self.mode(base, commit()), "full")

    def test_unavailable_diff_or_manifest_fail_closed(self):
        with self.repo() as (base, write, commit):
            write("src/menu/update_window.rs", "small change\n")
            head = commit()
            paths = ci.changed_paths(base, head)
            for fn in ("changed_entries", "changed_line_counts", "manifests_for_scope"):
                with self.subTest(fn=fn), patch.object(ci, fn, side_effect=ValueError("unavailable")):
                    self.assertEqual(ci.rust_validation_mode(base, head, paths), "full")


class EvidenceTests(unittest.TestCase):
    def setUp(self):
        self.now = datetime(2026, 11, 3, 12, tzinfo=timezone.utc)
        self.repo = "owner/project"
        self.runner = {"ImageOS": "macos15", "ImageVersion": "20261101", "RUNNER_ARCH": "ARM64"}
        self.entries = [("src/main.rs", "100644", "blob", "a" * 40),
                        (".github/workflows/ci.yml", "100644", "blob", "b" * 40)]
        self.digest = ci.fingerprint(self.entries)
        self.run = {"id": 7, "run_attempt": 1, "path": ci.WORKFLOW, "event": "pull_request",
                    "status": "completed", "conclusion": "success", "head_sha": "c" * 40,
                    "repository": {"full_name": self.repo}, "head_repository": {"full_name": self.repo},
                    "updated_at": "2026-11-03T11:00:00Z"}
        self.proof = {"schema": 1, "repository": self.repo, "run_id": 7, "run_attempt": 1,
                      "head_sha": "c" * 40, "tested_sha": "d" * 40, "input_sha256": self.digest,
                      "runner": self.runner, "advisory_revision": "e" * 40}
        self.artifact = {"id": 8, "name": "rust-validation-1", "expired": False,
                         "size_in_bytes": 1000, "created_at": "2026-11-03T10:59:59Z"}
        self.job = {"name": "Format, test, lint, and audit", "conclusion": "success",
                    "started_at": "2026-11-03T10:00:00Z", "completed_at": "2026-11-03T11:00:00Z",
                    "steps": [{"name": name, "conclusion": "success"} for name in ci.GATES]}
        self.tree = {"truncated": False,
                     "tree": [dict(zip(("path", "mode", "type", "sha"), e)) for e in self.entries]}
        self.tested_tree = copy.deepcopy(self.tree)

    def archive(self, proof=None, name="evidence.json", extra=None):
        stream = io.BytesIO()
        with zipfile.ZipFile(stream, "w", compression=zipfile.ZIP_DEFLATED) as archive:
            archive.writestr(name, json.dumps(self.proof if proof is None else proof))
            if extra:
                archive.writestr(extra, "extra")
        data = stream.getvalue()
        self.artifact["digest"] = "sha256:" + hashlib.sha256(data).hexdigest()
        return data

    def find(self):
        data = self.archive()

        def request(endpoint, binary=False):
            if endpoint.endswith("runs?status=success&per_page=20"):
                return {"workflow_runs": [self.run]}
            if endpoint.endswith("/artifacts"):
                return {"artifacts": [self.artifact]}
            if endpoint.endswith("/zip"):
                self.assertTrue(binary)
                return data
            if endpoint.endswith("/jobs"):
                return {"jobs": [self.job]}
            if "/git/trees/" in endpoint:
                return self.tested_tree if self.proof["tested_sha"] in endpoint else self.tree
            self.fail(endpoint)

        return ci.find_evidence(self.repo, self.digest, self.runner, "e" * 40, self.now, request)

    def test_complete_evidence_is_reused(self):
        self.assertEqual(self.find(), "https://github.com/owner/project/actions/runs/7")

    def test_every_proof_identity_field_must_match(self):
        for key in self.proof:
            with self.subTest(key=key):
                changed = copy.deepcopy(self.proof)
                changed[key] = "wrong"
                self.assertFalse(ci.matching_evidence(changed, self.run, self.repo,
                                                      self.digest, self.runner, "e" * 40))

    def test_failed_cancelled_fork_wrong_workflow_old_and_future_runs(self):
        changes = ({"conclusion": "failure"}, {"status": "in_progress"}, {"conclusion": "cancelled"},
                   {"path": ".github/workflows/other.yml"}, {"event": "pull_request_target"},
                   {"head_repository": {"full_name": "fork/project"}},
                   {"repository": {"full_name": "other/project"}},
                   {"updated_at": "2026-11-01T12:00:00Z"}, {"updated_at": "2026-11-04T12:00:00Z"})
        for change in changes:
            with self.subTest(change=change):
                self.assertFalse(ci.eligible_run(self.run | change, self.repo, self.now))

    def test_all_full_steps_must_have_executed(self):
        for status in ("skipped", "failure", "cancelled"):
            for index in range(len(ci.GATES)):
                job = copy.deepcopy(self.job)
                job["steps"][index]["conclusion"] = status
                self.assertFalse(ci.completed_gates([job], self.artifact, self.now))

    def test_producer_and_artifact_times_are_verified(self):
        for key, value in (("completed_at", "2026-11-01T11:00:00Z"),
                           ("completed_at", "2026-11-04T11:00:00Z")):
            self.assertFalse(ci.completed_gates([self.job | {key: value}], self.artifact, self.now))
        for created in ("2026-11-03T09:00:00Z", "2026-11-03T11:01:00Z"):
            self.assertFalse(ci.completed_gates([self.job], self.artifact | {"created_at": created}, self.now))

    def test_wrong_attempt_or_expired_artifact_is_not_reused(self):
        self.run["run_attempt"] = 2
        self.assertIsNone(self.find())
        self.run["run_attempt"] = 1
        self.artifact["expired"] = True
        self.assertIsNone(self.find())

    def test_independent_producer_tree_blocks_forged_claims(self):
        self.tree["tree"][1]["sha"] = "f" * 40
        self.assertIsNone(self.find())

    def test_tested_merge_tree_is_checked_independently(self):
        self.tested_tree["tree"][0]["sha"] = "f" * 40
        self.assertIsNone(self.find())

    def test_truncated_producer_or_tested_tree_is_not_reused(self):
        for tree in (self.tree, self.tested_tree):
            tree["truncated"] = True
            self.assertIsNone(self.find())
            tree["truncated"] = False

    def test_archive_shape_size_and_digest_fail_closed(self):
        data = self.archive()
        self.assertEqual(ci.archive_evidence(data, self.artifact), self.proof)
        with self.assertRaises(ValueError):
            ci.archive_evidence(data, self.artifact | {"digest": "sha256:wrong"})
        for name, extra in (("../evidence.json", None), ("evidence.json", "extra")):
            data = self.archive(name=name, extra=extra)
            with self.assertRaises(ValueError):
                ci.archive_evidence(data, self.artifact)
        data = self.archive(proof={"oversize": "a" * (ci.MAX_ARCHIVE_BYTES + 1)})
        with self.assertRaises(ValueError):
            ci.archive_evidence(data, self.artifact)
        with self.assertRaises(ValueError):
            ci.archive_evidence(b"a" * (ci.MAX_ARCHIVE_BYTES + 1), self.artifact)
        with self.assertRaises(zipfile.BadZipFile):
            ci.archive_evidence(b"invalid", {"digest": "sha256:" + hashlib.sha256(b"invalid").hexdigest()})
        data = self.archive(proof=[])
        with self.assertRaises(ValueError):
            ci.archive_evidence(data, self.artifact)

    def test_empty_advisory_response_is_unavailable(self):
        with patch.object(ci, "command", return_value=b""):
            with self.assertRaises(ValueError):
                ci.current_advisory_revision()

    def test_api_failure_forces_full_gate_without_leaking_error_output(self):
        with patch.dict(os.environ, {"GITHUB_EVENT_NAME": "pull_request", "GITHUB_REPOSITORY": self.repo, "CI_RUST_MODE": "full"}, clear=True), \
                patch.object(ci.sys, "argv", ["ci-validation.py", "reuse"]), \
                patch.object(ci, "tree_fingerprint", return_value=self.digest), \
                patch.object(ci, "runner_identity", return_value=self.runner), \
                patch.object(ci, "current_advisory_revision", side_effect=OSError("private error detail")), \
                contextlib.redirect_stdout(io.StringIO()) as output, \
                contextlib.redirect_stderr(io.StringIO()) as error:
            ci.main()
            self.assertIn("reused=false", output.getvalue())
            self.assertNotIn("private error detail", error.getvalue())

    def test_dispatch_does_not_attempt_reuse(self):
        with patch.dict(os.environ, {"GITHUB_EVENT_NAME": "workflow_dispatch", "CI_RUST_MODE": "full"}, clear=True), \
                patch.object(ci.sys, "argv", ["ci-validation.py", "reuse"]), \
                patch.object(ci, "find_evidence") as find, contextlib.redirect_stdout(io.StringIO()) as output:
            ci.main()
            find.assert_not_called()
            self.assertIn("reused=false", output.getvalue())


class ToolchainSetupModeTests(unittest.TestCase):
    def test_prepare_only_does_not_run_audit_and_full_still_runs_strict_audit(self):
        setup = Path(__file__).resolve().parents[1] / "scripts/cloud-setup.sh"
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp)
            trace = path / "trace"
            for name, script in {
                "rustup": '#!/bin/sh\nprintf "rustup %s\\n" "$*" >>"$SETUP_TEST_TRACE"\n',
                "cargo": ('#!/bin/sh\nprintf "cargo %s\\n" "$*" >>"$SETUP_TEST_TRACE"\n'
                          'if [ "$*" = "audit --version" ]; then echo "cargo-audit 0.23.0"; fi\n'),
                "uname": '#!/bin/sh\necho Linux\n',
            }.items():
                exe = path / name
                exe.write_text(script)
                exe.chmod(0o755)
            env = os.environ | {"PATH": str(path) + os.pathsep + os.environ["PATH"],
                                "SETUP_TEST_TRACE": str(trace)}
            for arguments, audit in ((["--prepare-only"], False), ([], True)):
                trace.write_text("")
                result = subprocess.run(["bash", str(setup), *arguments], capture_output=True, env=env)
                self.assertEqual(result.returncode, 0, result.stderr.decode())
                commands = trace.read_text().splitlines()
                self.assertTrue(any(line.startswith("rustup toolchain install ") for line in commands))
                self.assertIn("cargo fetch --locked --target aarch64-apple-darwin", commands)
                self.assertEqual("cargo audit --deny warnings" in commands, audit)
                self.assertEqual(any(line.startswith("cargo audit") for line in commands), audit)
            trace.write_text("")
            result = subprocess.run(["bash", str(setup), "--unknown"], capture_output=True, env=env)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(trace.read_text(), "")


class RequiredGateTests(unittest.TestCase):
    def test_failed_cancelled_or_incomplete_scope_never_passes_required_gate(self):
        workflow = (Path(__file__).resolve().parents[1] / ci.WORKFLOW).read_text()
        step = workflow.split("      - name: Require a successful scope decision\n", 1)[1]
        step = step.split("      - name:", 1)[0]
        script = "\n".join(line[10:] for line in step.split("        run: |\n", 1)[1].splitlines()
                           if line.startswith("          "))
        self.assertTrue(script)
        allowed = {("true", "false", "full"), ("true", "true", "full"),
                   ("true", "false", "ui"), ("false", "false", "none"),
                   ("false", "true", "none")}
        for result in ("success", "failure", "cancelled", "skipped"):
            for rust in ("true", "false", ""):
                for site in ("true", "false", "", "unknown"):
                    for mode in ("full", "ui", "none", "", "unknown"):
                        with self.subTest(result=result, rust=rust, site=site, mode=mode):
                            process = subprocess.run(
                                ["bash", "-eo", "pipefail", "-c", script],
                                env=os.environ | {"SCOPE_RESULT": result, "RUST_AFFECTED": rust,
                                                  "SITE_SELECTED": site, "CI_RUST_MODE": mode},
                                capture_output=True)
                            expected = result == "success" and (rust, site, mode) in allowed
                            self.assertEqual(process.returncode == 0, expected)

    def test_non_full_mode_cannot_reuse_or_record_full_evidence(self):
        for mode in ("ui", "none", "", "unknown"):
            for command in ("reuse", "record"):
                with self.subTest(mode=mode, command=command), \
                        patch.dict(os.environ, {"CI_RUST_MODE": mode}, clear=True), \
                        patch.object(ci.sys, "argv", ["ci-validation.py", command]), \
                        patch.object(ci, "command") as git, patch.object(ci, "find_evidence") as find:
                    with self.assertRaises(SystemExit):
                        ci.main()
                    git.assert_not_called()
                    find.assert_not_called()


if __name__ == "__main__":
    unittest.main()
