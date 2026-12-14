"""Prints a small sales report."""

SALES = [("north", 1200, 14), ("south", 950, 9), ("east", 3100, 31)]
RETURNS = [("north", 40, 1), ("east", 310, 5)]
TARGETS = [("north", 1500, 15), ("south", 900, 10), ("east", 3000, 30)]


def _format_row(region, amount, count):
    return region.ljust(8) + str(amount).rjust(7) + str(count).rjust(5)


def report():
    sections = [("SALES", SALES), ("RETURNS", RETURNS), ("TARGETS", TARGETS)]
    lines = []
    for index, (title, rows) in enumerate(sections):
        if index:
            lines.append("")
        lines.append(title)
        lines.extend(_format_row(*row) for row in rows)
    return "\n".join(lines)


if __name__ == "__main__":
    print(report())
