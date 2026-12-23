import json
import subprocess
import sys
import unittest

from inventory.models import Item
from inventory.store import Store


def run(*args):
    return subprocess.run(
        [sys.executable, "-m", "inventory", *args], capture_output=True, text=True, check=True
    ).stdout


class StoreTest(unittest.TestCase):
    def test_sorted(self):
        store = Store([Item("b", "B", 1.0, 1), Item("a", "A", 2.0, 2)])
        self.assertEqual([i.sku for i in store.sorted_items()], ["a", "b"])

    def test_cli_list(self):
        self.assertEqual(run("list").splitlines()[0], "A-100  Anchor     12.50 x 3")

    def test_total_value(self):
        self.assertEqual(Store([Item("a", "A", 1.5, 2)]).total_value(), 3.0)

    def test_cli_json(self):
        self.assertEqual(json.loads(run("list", "--json"))[0]["sku"], "A-100")


if __name__ == "__main__":
    unittest.main()
