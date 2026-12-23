RATE = 0.2


def compute_tax(amount):
    """Tax due on `amount`, rounded to cents."""
    return round(amount * RATE, 2)
