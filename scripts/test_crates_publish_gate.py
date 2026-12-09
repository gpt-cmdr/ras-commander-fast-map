"""Offline tests for the shared crates.io git-dependency gate and workflow wiring."""
from __future__ import annotations

import contextlib
import io
from pathlib import Path
import tempfile
import unittest

import crates_publish_gate as gate
import github_release as release

ROOT = Path(__file__).resolve().parents[1]

REGISTRY_ONLY_LOCK = """\
version = 4

[[package]]
name = "serde"
version = "1.0.219"
source = "registry+https://github.com/rust-lang/crates.io-index"
"""

GIT_DEP_LOCK = """\
version = 4

[[package]]
name = "serde"
version = "1.0.219"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "terrio"
version = "0.10.0"
source = "git+https://github.com/CLB-Engineering-Corporation/terrio?rev=47580aa1#47580aa1"
"""


class CratesPublishGateTest(unittest.TestCase):
    def test_registry_only_lockfile_is_publishable(self):
        with tempfile.TemporaryDirectory() as tmp:
            lock = Path(tmp) / "Cargo.lock"
            out = Path(tmp) / "gh_output.txt"
            lock.write_text(REGISTRY_ONLY_LOCK, encoding="utf-8")
            stdout, stderr = io.StringIO(), io.StringIO()
            with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
                rc_check = gate.main(["--lockfile", str(lock), "--check", "--warn"])
                rc_out = gate.main(["--lockfile", str(lock), "--github-output", str(out), "--warn"])
            self.assertEqual(rc_check, 0)
            self.assertEqual(rc_out, 0)
            self.assertEqual(stdout.getvalue(), "")
            self.assertEqual(stderr.getvalue(), "")
            self.assertEqual(
                out.read_text(encoding="utf-8"),
                "has_git_deps=false\ncrates_publishable=true\n",
            )

    def test_git_source_lockfile_blocks_and_warns_loudly(self):
        with tempfile.TemporaryDirectory() as tmp:
            lock = Path(tmp) / "Cargo.lock"
            out = Path(tmp) / "gh_output.txt"
            lock.write_text(GIT_DEP_LOCK, encoding="utf-8")
            stdout, stderr = io.StringIO(), io.StringIO()
            with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
                rc_check = gate.main(["--lockfile", str(lock), "--check", "--warn"])
            self.assertEqual(rc_check, 1)
            self.assertEqual(stdout.getvalue().strip(), gate.SKIP_WARNING)
            self.assertIn("terrio", stderr.getvalue())

            stdout2, stderr2 = io.StringIO(), io.StringIO()
            with contextlib.redirect_stdout(stdout2), contextlib.redirect_stderr(stderr2):
                rc_out = gate.main(["--lockfile", str(lock), "--github-output", str(out), "--warn"])
            self.assertEqual(rc_out, 0)
            self.assertEqual(stdout2.getvalue().strip(), gate.SKIP_WARNING)
            self.assertEqual(
                out.read_text(encoding="utf-8"),
                "has_git_deps=true\ncrates_publishable=false\n",
            )

    def test_repo_cargo_lock_detects_terrio_git_pin(self):
        publishable, deps = gate.is_crates_publishable(ROOT / "Cargo.lock")
        self.assertFalse(publishable)
        names = {name for name, _ in deps}
        self.assertIn("terrio", names)

    def test_workflows_share_gate_and_guard_release_steps(self):
        ci = (ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")
        rel = (ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8")
        self.assertIn("python scripts/crates_publish_gate.py --check --warn", ci)
        self.assertIn(
            'python scripts/crates_publish_gate.py --github-output "$GITHUB_OUTPUT" --warn',
            rel,
        )
        self.assertIn("crates_publishable: ${{ steps.crates-gate.outputs.crates_publishable }}", rel)
        self.assertIn("needs.version.outputs.crates_publishable == 'true'", rel)
        self.assertIn("needs.version.outputs.crates_publishable != 'true'", rel)
        # Checksums without crate must not glob *.crate.
        self.assertIn("sha256sum *.whl *.tar.gz BUILD-*.json > SHA256SUMS", rel)
        self.assertIn("sha256sum *.whl *.tar.gz *.crate BUILD-*.json > SHA256SUMS", rel)
        # Skip warning text matches exact required phrasing.
        self.assertEqual(
            gate.SKIP_WARNING,
            "::warning::crates.io publish skipped: git dependency (see #70)",
        )
        self.assertIn(gate.SKIP_WARNING, rel)

    def test_github_release_verify_accepts_dist_without_crate(self):
        with tempfile.TemporaryDirectory() as tmp:
            dist = Path(tmp)
            files = {
                "ras_commander_fast_map-0.23.0-cp313-cp313-manylinux_2_28_x86_64.whl": b"whl-linux",
                "ras_commander_fast_map-0.23.0-cp313-cp313-win_amd64.whl": b"whl-win",
                "ras_commander_fast_map-0.23.0.tar.gz": b"sdist",
                "BUILD-linux_x86_64.json": b'{"ok":true}',
            }
            import hashlib

            lines = []
            for name, data in files.items():
                (dist / name).write_bytes(data)
                lines.append(f"{hashlib.sha256(data).hexdigest()}  {name}")
            (dist / "SHA256SUMS").write_text("\n".join(lines) + "\n", encoding="utf-8")
            self.assertEqual(release.verify_dir(dist, strict=True), sorted(files))


if __name__ == "__main__":
    unittest.main()
