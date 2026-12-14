import json
import sys
from dataclasses import asdict

from .store import Store


def main(argv):
    store = Store.load()
    if argv[:1] == ["list"]:
        if "--json" in argv[1:]:
            print(json.dumps([asdict(i) for i in store.sorted_items()]))
            return 0
        for item in store.sorted_items():
            print(f"{item.sku}  {item.name:<8} {item.price:>7.2f} x {item.quantity}")
        return 0
    if argv[:1] == ["total"]:
        print(f"{store.total_value():.2f}")
        return 0
    print("usage: python3 -m inventory list [--json] | total", file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
