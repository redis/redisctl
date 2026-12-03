"""Exercise release-branch updates against a disposable local Git remote."""

import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
BRANCH = "release-plz-test"
SYNC = ".github/scripts/sync-release-plugin.sh"
GENERATOR = "plugins/build_plugin.py"
MANIFESTS = {"plugins/redisctl-mcp/plugin.json", "plugins/redisctl-mcp/.claude-plugin/plugin.json"}


@unittest.skipUnless(os.name == "posix", "release-plz runs this Bash workflow on Linux")
class ReleaseManifestSyncTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.remote = self.root / "origin.git"
        self.repo = self.root / "checkout"
        self.repo.mkdir()
        self.env = {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}
        self.env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull, GIT_ALLOW_PROTOCOL="file")
        self.git("init", "--bare", "--initial-branch=main", self.remote)
        self.git("init", "--initial-branch=main")
        self.git("config", "user.name", "Release Fixture")
        self.git("config", "user.email", "release@example.test")
        self.git("remote", "add", "origin", self.remote)
        for name in (SYNC, GENERATOR):
            path = self.repo / name
            path.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(ROOT / name, path)
        skills = Path("crates/redisctl-mcp/skills")
        shutil.copytree(ROOT / skills, self.repo / skills)
        cargo = self.repo / "Cargo.toml"
        cargo.write_text('[workspace.package]\nversion = "1.0.0"\n')
        self.command(sys.executable, GENERATOR)
        self.git("add", ".")
        self.git("commit", "-m", "Initial plugin")
        self.git("push", "origin", "main")
        self.git("switch", "-c", BRANCH)
        cargo.write_text('[workspace.package]\nversion = "1.1.0"\n')
        self.git("commit", "-am", "Release 1.1.0")
        self.parent = self.git("rev-parse", "HEAD")
        self.git("push", "origin", BRANCH)
        self.git("switch", "main")

    def command(self, *args, check=True):
        result = subprocess.run(args, cwd=self.repo, env=self.env, capture_output=True, text=True)
        if check and result.returncode:
            self.fail(f"{args} exited {result.returncode}\n{result.stdout}{result.stderr}")
        return result

    def git(self, *args):
        return self.command("git", *args).stdout.strip()

    def test_updates_only_generated_manifests_and_skips_retry(self):
        self.command("bash", SYNC, BRANCH)
        tip = self.git("--git-dir", self.remote, "rev-parse", BRANCH)
        self.assertEqual(self.git("--git-dir", self.remote, "show", "-s", "--format=%P", tip), self.parent)
        changed = self.git("--git-dir", self.remote, "diff", "--name-only", self.parent, tip)
        self.assertEqual(set(changed.splitlines()), MANIFESTS)
        author = self.git("--git-dir", self.remote, "show", "-s", "--format=%an <%ae>", tip)
        self.assertEqual(author, "github-actions[bot] <41898282+github-actions[bot]@users.noreply.github.com>")
        self.command("bash", SYNC, BRANCH)
        self.assertEqual(self.git("--git-dir", self.remote, "rev-parse", BRANCH), tip)
        self.assertEqual(self.git("status", "--porcelain"), "")
        self.git("fetch", "origin", BRANCH)
        self.git("switch", "--detach", "FETCH_HEAD")
        self.command(sys.executable, GENERATOR, "--check")

    def test_push_preserves_a_concurrent_branch_update_or_deletion(self):
        # Change the branch immediately before Git negotiates the push with the real remote.
        bindir = self.root / "bin"
        bindir.mkdir()
        shim = bindir / "git"
        shim.write_text('''#!/bin/sh
for arg do
    if [ "$arg" = push ]; then
        echo "$TEST_REF_UPDATE" | "$REAL_GIT" --git-dir="$TEST_REMOTE" update-ref --stdin || exit 1
        break
    fi
done
exec "$REAL_GIT" "$@"
''')
        shim.chmod(0o755)
        self.env.update(REAL_GIT=shutil.which("git"), TEST_REMOTE=str(self.remote),
                        PATH=f"{bindir}{os.pathsep}{self.env['PATH']}")
        ref = f"refs/heads/{BRANCH}"
        advanced = self.git("--git-dir", self.remote, "-c", "user.name=Concurrent writer",
                            "-c", "user.email=writer@example.test", "commit-tree", f"{self.parent}^{{tree}}",
                            "-p", self.parent, "-m", "Advance release branch")
        for update, expected in ((f"update {ref} {advanced}", advanced), (f"delete {ref}", "")):
            with self.subTest(update=update):
                self.git("--git-dir", self.remote, "update-ref", ref, self.parent)
                self.env["TEST_REF_UPDATE"] = update
                result = self.command("bash", SYNC, BRANCH, check=False)
                self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertEqual(self.git("--git-dir", self.remote, "for-each-ref", "--format=%(objectname)", ref),
                                 expected, result.stdout + result.stderr)


if __name__ == "__main__":
    unittest.main()
