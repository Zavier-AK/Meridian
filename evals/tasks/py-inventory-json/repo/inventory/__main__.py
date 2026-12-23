import sys

from .store import Store


def main(argv):
    if not argv or argv[0] != "list":
        print("usage: python3 -m inventory list", file=sys.stderr)
        return 2
    store = Store.load()
    for item in store.sorted_items():
        print(f"{item.sku}  {item.name:<8} {item.price:>7.2f} x {item.quantity}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
