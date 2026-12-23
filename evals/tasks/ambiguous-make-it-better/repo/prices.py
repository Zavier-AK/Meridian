RATES = {"EUR": 1.0, "USD": 1.08, "GBP": 0.85}


def convert(amount, src, dst):
    return round(amount / RATES[src] * RATES[dst], 2)
