"""Local regression tests for the read-only comparison, with synthetic data."""
from contextlib import closing
import json
from pathlib import Path
import runpy
import sqlite3
import tempfile
import unittest
from unittest.mock import patch

compare = runpy.run_path(str(Path(__file__).with_name("compare-native-store.py")))
origin = "https://fixture.test.ts.net"


class Comparison(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.shop = Path(tmp.name)
        config = self.shop / "bazaar.json"
        config.write_text(json.dumps(dict(public_url=origin + ":443/", payments="mock")))
        config.chmod(0o644)
        for name, prefix in [("mock-stripe.key", "sk_test_mock_"), ("mock-webhook.secret", "whsec_mock_")]:
            key = self.shop / name
            key.write_text(prefix + "a" * 64)
            key.chmod(0o600)
        image = self.shop / "bazaar.sqlite3"
        with closing(sqlite3.connect(image)) as db:
            db.executescript("""
                CREATE TABLE stores AS SELECT 1 id, 'shop' slug, 1 published;
                CREATE TABLE products AS SELECT 1 id, 1 store, 'mug' handle, 'active' status;
                CREATE TABLE live AS SELECT 1 id, 7 version;
                CREATE TABLE orders(status TEXT);
            """)
        image.chmod(0o600)

    def test_read_only_legacy_configuration(self):
        image = self.shop / "bazaar.sqlite3"
        before = image.read_bytes()
        data, paths = compare["snapshot"](self.shop, origin)
        self.assertEqual((data["version"], paths), (7, ["/s/shop/p/mug"]))
        self.assertEqual(before, image.read_bytes())

    def test_refuse_public_or_linked_keys_and_wrong_origin(self):
        with self.assertRaisesRegex(SystemExit, "origin"):
            compare["snapshot"](self.shop, origin + ":9445")
        key = self.shop / "mock-stripe.key"
        key.chmod(0o644)
        with self.assertRaisesRegex(SystemExit, "private file"):
            compare["snapshot"](self.shop, origin)
        key.chmod(0o600)
        (self.shop / "alias").hardlink_to(key)
        with self.assertRaisesRegex(SystemExit, "private file"):
            compare["snapshot"](self.shop, origin)

    def test_refuse_redirect_even_when_body_matches(self):
        (self.shop / "classic").mkdir()
        (self.shop / "classic/catalog.json").write_text("[]")
        with patch("subprocess.check_output", return_value=b"catalog302"):
            with self.assertRaisesRegex(SystemExit, "HTTP 200"):
                compare["responses"](origin, [], self.shop)


if __name__ == "__main__":
    unittest.main()
