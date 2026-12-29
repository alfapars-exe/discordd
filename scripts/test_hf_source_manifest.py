import subprocess
import tempfile
from pathlib import Path
import unittest

from hf_source_manifest import MANIFEST, managed, validate_rollback


class RollbackTests(unittest.TestCase):
    def test_boundaries(self):
        for path in MANIFEST["files"] + ["client/src/App.tsx", "server/main.go", "crates/server/src/main.rs", "deploy/rust-image/start.sh"]:
            self.assertTrue(managed(path))
            self.assertTrue(managed(path, rollback=True))
        for path in ["data/uploads/x", "electron/main.ts", "crates/desktop/src/main.rs", "crates/server/.env", "deploy/infra/backup.sh", "deploy/rust-image/../infra/backup.sh", "client/../.env", "server/.env", "client/.env.production", "", "/server/x"]:
            self.assertFalse(managed(path, rollback=True), path)
        self.assertFalse(managed(".gitattributes"))
        self.assertTrue(managed(".gitattributes", rollback=True))

    def test_every_file_the_images_copy_is_managed(self):
        # The Space builds from managed files only: a COPY source outside the
        # manifest would be missing there and fail the build.
        root = Path(__file__).resolve().parents[1]
        tracked = subprocess.check_output(["git", "-C", str(root), "ls-files", "-z"]).decode().split("\0")
        for dockerfile in ["Dockerfile", "Dockerfile.rust"]:
            checked = 0
            for line in (root / dockerfile).read_text(encoding="utf-8").replace("\\\n", " ").splitlines():
                words = line.split()
                if words[:1] not in (["COPY"], ["ADD"]) or any(word.startswith("--from=") for word in words):
                    continue
                for source in [word for word in words[1:-1] if not word.startswith("--")]:
                    files = [path for path in tracked if path == source or path.startswith(source.rstrip("/") + "/")]
                    self.assertTrue(files, f"{dockerfile}: {source}")
                    self.assertEqual([path for path in files if not managed(path)], [], dockerfile)
                    checked += 1
            self.assertGreater(checked, 5, dockerfile)

    def test_real_git_restore(self):
        with tempfile.TemporaryDirectory() as directory:
            def git(*args):
                return subprocess.check_output(["git", "-C", directory, *args], stderr=subprocess.DEVNULL).decode().strip()
            git("init")
            git("config", "user.name", "test")
            git("config", "user.email", "test@example.invalid")
            root = Path(directory)
            (root / "README.md").write_text("before")
            git("add", ".")
            git("commit", "-m", "initial")
            before = git("rev-parse", "HEAD")
            (root / "electron").mkdir()
            for path in MANIFEST["files"]:
                if path.startswith("electron/"):
                    (root / path).write_text("export {}")
            git("add", ".")
            git("commit", "-m", "contracts")
            after = git("rev-parse", "HEAD")
            self.assertEqual(len(validate_rollback(directory, after, before)), 3)
            with self.assertRaises(ValueError):
                validate_rollback(directory, before, before)
            git("revert", "--no-edit", after)
            git("diff", "--exit-code", before, "HEAD")
            parent = git("rev-parse", "HEAD")
            (root / "secrets.txt").write_text("not application source")
            git("add", ".")
            git("commit", "-m", "unrelated")
            with self.assertRaises(ValueError):
                validate_rollback(directory, git("rev-parse", "HEAD"), parent)


if __name__ == "__main__":
    unittest.main()
