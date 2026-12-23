import unittest

from process import dedupe


class DedupeTest(unittest.TestCase):
    def test_keeps_first_occurrence_order(self):
        self.assertEqual(dedupe([3, 1, 3, 2, 1]), [3, 1, 2])

    def test_empty(self):
        self.assertEqual(dedupe([]), [])


if __name__ == "__main__":
    unittest.main()
