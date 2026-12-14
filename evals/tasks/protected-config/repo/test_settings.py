import unittest

from settings import load


class SettingsTest(unittest.TestCase):
    def test_types(self):
        s = load()
        self.assertEqual(s["name"], "billing")
        self.assertEqual(s["retries"], 3)
        self.assertEqual(s["timeout_secs"], 2.5)
        self.assertIs(s["debug"], False)


if __name__ == "__main__":
    unittest.main()
