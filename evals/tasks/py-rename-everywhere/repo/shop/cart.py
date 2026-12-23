from .tax import calc_tax


def total(prices):
    subtotal = sum(prices)
    return round(subtotal + calc_tax(subtotal), 2)
