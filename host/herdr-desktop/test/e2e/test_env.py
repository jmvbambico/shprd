"""The e2e harness's own checks: a private window's shells never read the person's shell files."""
import os
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import scenario as sc  # noqa: E402


class EnvIsolation(unittest.TestCase):
    def setUp(self):
        self.base = tempfile.mkdtemp(prefix="shpe2e-test-", dir="/private/tmp")
        self.addCleanup(lambda: subprocess.run(["rm", "-rf", self.base]))

    def test_zdotdir_is_private_with_minimal_zshrc(self):
        e = sc.Env(self.base).env("/x/bin")
        self.assertTrue(e["ZDOTDIR"].startswith(self.base + "/"))
        rc = open(f"{e['ZDOTDIR']}/.zshrc").read()
        self.assertIn("/x/bin", rc)
        self.assertNotIn(sc.HOME + "/.zshrc", rc)
        self.assertEqual(sc.isolation_problems(e, self.base, True), [])

    def test_private_home_has_the_same_rc_and_no_real_rc(self):
        e = sc.Env(self.base).env("/x/bin")
        self.assertTrue(os.path.isfile(f"{e['HOME']}/.zshrc"))
        self.assertNotEqual(e["HOME"], sc.HOME)

    def test_private_home_is_under_the_root(self):
        e = sc.Env(self.base).env("/x/bin")
        self.assertTrue(e["HOME"].startswith(self.base + "/"))
        self.assertEqual(sc.isolation_problems(e, self.base, True), [])

    def test_detects_leaks(self):
        self.assertTrue(sc.isolation_problems({"ZDOTDIR": sc.HOME, "HOME": sc.HOME}, self.base, True))


if __name__ == "__main__":
    unittest.main()
