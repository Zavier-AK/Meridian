from .tax import compute_tax


def total(prices):
    subtotal = sum(prices)
    return round(subtotal + compute_tax(subtotal), 2)
