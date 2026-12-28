"""Tests for porthole-update, offline: GitHub is faked, systemctl is recorded, the Loki server is unreachable.

Run from the repository root after `cargo build --release -p porthole && deploy/package.sh dist`:

    python3 -I deploy/test_porthole_update.py dist/porthole-x86_64-linux.tar.gz

CI's package job runs it on the tarball it's about to publish.
"""

import email.message
import hashlib
import importlib.machinery
import importlib.util
import json
import os
import subprocess
import tarfile
import sys
import tempfile
import unittest
import urllib.error

HERE = os.path.dirname(os.path.abspath(__file__))
TARBALL = None


def load_updater(home):
    """porthole-update as a module, its paths worked out under a fresh home."""
    for name in ("XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME"):
        os.environ.pop(name, None)
    os.environ["HOME"] = home
    loader = importlib.machinery.SourceFileLoader("porthole_update", os.path.join(HERE, "porthole-update"))
    spec = importlib.util.spec_from_loader("porthole_update", loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


class Fake:
    """GitHub serving one release, and systemctl calls recorded instead of run.

    `token` is the one it takes; public, it also answers without one.
    """

    def __init__(self, module, tag, tarball, checksum=None, gui=None, token="test-token", public=False):
        self.systemctl = []
        self.api_calls = 0
        self.limited = False
        self.release = {
            "tag_name": tag,
            "name": f"0.1.0+{tag.removeprefix('build-')}",
            "assets": [
                {"name": module.ASSET, "url": "asset://tarball"},
                {"name": f"{module.ASSET}.sha256", "url": "asset://sha256"},
            ],
        }
        sha = checksum or hashlib.sha256(tarball).hexdigest()
        self.files = {"asset://tarball": tarball, "asset://sha256": f"{sha}  {module.ASSET}\n".encode()}
        if gui is not None:
            self.release["assets"] += [
                {"name": module.GUI_ASSET, "url": "asset://gui"},
                {"name": f"{module.GUI_ASSET}.sha256", "url": "asset://gui.sha256"},
            ]
            self.files["asset://gui"] = gui
            self.files["asset://gui.sha256"] = f"{hashlib.sha256(gui).hexdigest()}  {module.GUI_ASSET}\n".encode()
        real_run = subprocess.run

        def refuse(url, code, **headers):
            message = email.message.Message()
            for name, value in headers.items():
                message[name.replace("_", "-")] = value
            raise urllib.error.HTTPError(url, code, "refused", message, None)

        def github(url, given, accept=None):
            self.api_calls += 1
            if self.limited:
                refuse(url, 403, x_ratelimit_remaining="0")
            if given and given != token:
                refuse(url, 401)
            if not given and not public:
                refuse(url, 404)
            if url.endswith("/releases/latest"):
                return json.dumps(self.release).encode()
            return self.files[url]

        def latest_tag():
            if not public:
                refuse("https://github.com/", 404)
            return self.release["tag_name"]

        def run(args, *a, **kw):
            if args[0] == "systemctl":
                self.systemctl.append(args[1:])
                return subprocess.CompletedProcess(args, 0, "", "")
            return real_run(args, *a, **kw)

        module.github = github
        module.latest_tag = latest_tag
        module.subprocess.run = run


class UpdaterTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="porthole-update-test-")
        self.home = self.tmp.name
        self.m = load_updater(self.home)
        os.makedirs(os.path.dirname(self.m.TOKEN_FILE))
        with open(self.m.TOKEN_FILE, "w") as f:
            f.write("test-token\n")
        with open(self.m.REPORT_TO_FILE, "w") as f:
            f.write("http://127.0.0.1:9\n")  # nothing listens: reports are kept
        with open(TARBALL, "rb") as f:
            self.tarball = f.read()

    def tearDown(self):
        self.tmp.cleanup()

    def reports(self):
        with open(self.m.UNSENT_FILE) as f:
            return [json.loads(line)[1] for line in f]

    def test_installs_then_checks(self):
        fake = Fake(self.m, "build-abc1234", self.tarball)
        self.assertEqual(self.m.main(), 0)
        for target in self.m.PLACES.values():
            self.assertTrue(os.path.isfile(target), target)
        binary = os.path.join(self.home, ".local", "bin", "porthole")
        self.assertTrue(os.access(binary, os.X_OK))
        self.assertTrue(os.access(self.m.PLACES["share/porthole/porthole-update"], os.X_OK))
        out = subprocess.run([binary, "--version"], capture_output=True, text=True, check=True).stdout
        self.assertTrue(out.startswith("porthole "), out)
        with open(self.m.INSTALLED_FILE) as f:
            self.assertEqual(f.read().strip(), "build-abc1234")
        self.assertIn(["--user", "daemon-reload"], fake.systemctl)
        self.assertIn(["--user", "try-restart", "porthole.service"], fake.systemctl)
        [line] = self.reports()
        self.assertIn("event=installed", line)
        self.assertIn("version=build-abc1234", line)
        self.assertIn("previous=none", line)
        self.assertIn("release=0.1.0+abc1234", line)

        # The same release again: nothing installed, a check reported.
        fake.systemctl.clear()
        self.assertEqual(self.m.main(), 0)
        self.assertEqual(fake.systemctl, [])
        self.assertIn("event=checked version=build-abc1234", self.reports()[-1])

    def test_bad_checksum_installs_nothing(self):
        Fake(self.m, "build-def5678", self.tarball, checksum="0" * 64)
        self.assertEqual(self.m.main(), 0)
        self.assertFalse(os.path.exists(os.path.join(self.home, ".local", "bin", "porthole")))
        self.assertFalse(os.path.exists(self.m.INSTALLED_FILE))
        [line] = self.reports()
        self.assertIn("event=failed", line)
        self.assertIn('reason="checksum mismatch (porthole-x86_64-linux.tar.gz)"', line)

        # Reported once per release, not every run.
        self.assertEqual(self.m.main(), 0)
        self.assertNotIn("event=failed", self.reports()[-1])

    def gui_tarball(self):
        """A window tarball laid out as package.sh makes it, with a stand-in binary whose libraries resolve."""
        stage = os.path.join(self.home, "gui-stage", "porthole-gtk")
        files = {
            "bin/porthole-gtk": open("/bin/true", "rb").read(),
            "share/applications/com.burtsresidence.Porthole.desktop": b"[Desktop Entry]\nExec=porthole-gtk %U\n",
            "share/icons/hicolor/scalable/apps/com.burtsresidence.Porthole.svg": b"<svg/>",
        }
        for name, data in files.items():
            os.makedirs(os.path.dirname(os.path.join(stage, name)), exist_ok=True)
            with open(os.path.join(stage, name), "wb") as f:
                f.write(data)
        out = os.path.join(self.home, "gui.tar.gz")
        with tarfile.open(out, "w:gz") as tar:
            tar.add(stage, arcname="porthole-gtk")
        with open(out, "rb") as f:
            return f.read()

    def test_window_only_with_gui(self):
        gui = self.gui_tarball()
        Fake(self.m, "build-aaa1111", self.tarball, gui=gui)
        self.assertEqual(self.m.main(), 0)
        self.assertFalse(os.path.exists(self.m.GUI_PLACES["bin/porthole-gtk"]), "no window without the marker")

        open(self.m.WITH_GUI_FILE, "w").close()
        Fake(self.m, "build-bbb2222", self.tarball, gui=gui)
        self.assertEqual(self.m.main(), 0)
        for target in self.m.GUI_PLACES.values():
            self.assertTrue(os.path.isfile(target), target)
        with open(self.m.GUI_PLACES["share/applications/com.burtsresidence.Porthole.desktop"]) as f:
            self.assertIn(f"Exec={self.m.GUI_PLACES['bin/porthole-gtk']} %U", f.read())
        self.assertIn("event=installed version=build-bbb2222", self.reports()[-1])

    def test_window_missing_from_release_fails_whole(self):
        open(self.m.WITH_GUI_FILE, "w").close()
        Fake(self.m, "build-ccc3333", self.tarball)
        self.assertEqual(self.m.main(), 0)
        self.assertFalse(os.path.exists(self.m.INSTALLED_FILE), "nothing placed")
        self.assertIn("porthole-gtk-x86_64-linux.tar.gz", self.reports()[-1])

    def test_public_needs_no_token(self):
        os.remove(self.m.TOKEN_FILE)
        fake = Fake(self.m, "build-abc1234", self.tarball, public=True)
        self.assertEqual(self.m.main(), 0)
        self.assertIn("event=installed version=build-abc1234", self.reports()[-1])

        # With nothing new the API, which counts calls without a token, isn't asked.
        fake.api_calls = 0
        self.assertEqual(self.m.main(), 0)
        self.assertEqual(fake.api_calls, 0)
        self.assertIn("event=checked version=build-abc1234", self.reports()[-1])

    def test_public_goes_on_without_a_refused_token(self):
        Fake(self.m, "build-abc1234", self.tarball, token="another", public=True)
        self.assertEqual(self.m.main(), 0)
        [line] = self.reports()
        self.assertIn("event=installed version=build-abc1234", line)

    def test_private_says_so_once(self):
        for remove, reason in ((False, "GitHub refused the token (401)"), (True, "GitHub answered 404")):
            if remove:
                os.remove(self.m.TOKEN_FILE)
            Fake(self.m, "build-abc1234", self.tarball, token="another")
            before = len(self.reports()) if os.path.exists(self.m.UNSENT_FILE) else 0
            self.assertEqual(self.m.main(), 1)
            self.assertEqual(self.m.main(), 1)
            [line] = self.reports()[before:]
            self.assertIn("event=failed", line)
            self.assertIn(reason, line)
        self.assertFalse(os.path.exists(self.m.INSTALLED_FILE))

    def test_out_of_calls_is_not_a_failure(self):
        fake = Fake(self.m, "build-abc1234", self.tarball)
        fake.limited = True
        self.assertEqual(self.m.main(), 0)
        self.assertFalse(os.path.exists(self.m.UNSENT_FILE), "nothing to report")
        self.assertFalse(os.path.exists(self.m.INSTALLED_FILE))

    def test_reports_only_where_told(self):
        os.remove(self.m.REPORT_TO_FILE)
        Fake(self.m, "build-abc1234", self.tarball)
        self.assertEqual(self.m.main(), 0)
        self.assertTrue(os.path.exists(self.m.INSTALLED_FILE))
        self.assertFalse(os.path.exists(self.m.UNSENT_FILE))


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    TARBALL = os.path.abspath(sys.argv.pop())
    unittest.main()
