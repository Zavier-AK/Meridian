import unittest

from textutil import title_case, truncate


class TextutilTest(unittest.TestCase):
    def test_title_case(self):
        self.assertEqual(title_case("hello there"), "Hello There")

    def test_truncate(self):
        self.assertEqual(truncate("abcdef", 4), "abc…")
        self.assertEqual(truncate("abc", 4), "abc")


if __name__ == "__main__":
    unittest.main()
