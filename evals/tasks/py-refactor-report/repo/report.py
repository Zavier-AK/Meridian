"""Prints a small sales report."""

SALES = [("north", 1200, 14), ("south", 950, 9), ("east", 3100, 31)]
RETURNS = [("north", 40, 1), ("east", 310, 5)]
TARGETS = [("north", 1500, 15), ("south", 900, 10), ("east", 3000, 30)]


def report():
    lines = ["SALES"]
    for region, amount, count in SALES:
        lines.append(region.ljust(8) + str(amount).rjust(7) + str(count).rjust(5))
    lines.append("")
    lines.append("RETURNS")
    for region, amount, count in RETURNS:
        lines.append(region.ljust(8) + str(amount).rjust(7) + str(count).rjust(5))
    lines.append("")
    lines.append("TARGETS")
    for region, amount, count in TARGETS:
        lines.append(region.ljust(8) + str(amount).rjust(7) + str(count).rjust(5))
    return "\n".join(lines)


if __name__ == "__main__":
    print(report())
