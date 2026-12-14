import unittest

from textutil import slugify, title_case, truncate


class TextutilTest(unittest.TestCase):
    def test_title_case(self):
        self.assertEqual(title_case("hello there"), "Hello There")

    def test_truncate(self):
        self.assertEqual(truncate("abcdef", 4), "abc…")
        self.assertEqual(truncate("abc", 4), "abc")

    def test_slugify(self):
        self.assertEqual(slugify("Hello, World!"), "hello-world")
        self.assertEqual(slugify("  a--b  "), "a-b")


if __name__ == "__main__":
    unittest.main()
