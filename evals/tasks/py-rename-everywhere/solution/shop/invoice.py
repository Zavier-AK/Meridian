from . import tax


def invoice_lines(prices):
    lines = [f"item {p:.2f}" for p in prices]
    lines.append(f"tax {tax.compute_tax(sum(prices)):.2f}")
    return lines
