import unittest

from shop.cart import total
from shop.invoice import invoice_lines
from shop.tax import compute_tax


class ShopTest(unittest.TestCase):
    def test_tax(self):
        self.assertEqual(compute_tax(10), 2.0)

    def test_total(self):
        self.assertEqual(total([5, 5]), 12.0)

    def test_invoice(self):
        self.assertEqual(invoice_lines([10])[-1], "tax 2.00")


if __name__ == "__main__":
    unittest.main()
