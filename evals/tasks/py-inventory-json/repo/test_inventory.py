import subprocess
import sys
import unittest

from inventory.models import Item
from inventory.store import Store


class StoreTest(unittest.TestCase):
    def test_sorted(self):
        store = Store([Item("b", "B", 1.0, 1), Item("a", "A", 2.0, 2)])
        self.assertEqual([i.sku for i in store.sorted_items()], ["a", "b"])

    def test_cli_list(self):
        out = subprocess.run(
            [sys.executable, "-m", "inventory", "list"], capture_output=True, text=True, check=True
        ).stdout
        self.assertEqual(out.splitlines()[0], "A-100  Anchor     12.50 x 3")


if __name__ == "__main__":
    unittest.main()
