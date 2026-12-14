import unittest

from greet import greet


class GreetTest(unittest.TestCase):
    def test_informal(self):
        self.assertEqual(greet("Ada"), "Hello Ada!")

    def test_formal(self):
        self.assertEqual(greet("Ada", formal=True), "Good day, Ada.")

    def test_blank_name(self):
        self.assertEqual(greet("  "), "Hi there!")


if __name__ == "__main__":
    unittest.main()
