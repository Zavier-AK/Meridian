import csv
from pathlib import Path

from .models import Item

DEFAULT_DATA = Path(__file__).with_name("items.csv")


class Store:
    def __init__(self, items):
        self.items = {item.sku: item for item in items}

    @classmethod
    def load(cls, path=DEFAULT_DATA):
        with open(path, newline="") as handle:
            rows = list(csv.DictReader(handle))
        return cls(
            Item(r["sku"], r["name"], float(r["price"]), int(r["quantity"])) for r in rows
        )

    def sorted_items(self):
        return [self.items[sku] for sku in sorted(self.items)]

    def total_value(self):
        return round(sum(i.price * i.quantity for i in self.items.values()), 2)
