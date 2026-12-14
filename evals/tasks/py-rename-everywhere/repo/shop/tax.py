RATE = 0.2


def calc_tax(amount):
    """Tax due on `amount`, rounded to cents."""
    return round(amount * RATE, 2)
