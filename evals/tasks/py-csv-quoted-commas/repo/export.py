"""Reads customers and writes them back out with an upper-cased city column."""
import sys


def read_rows(path):
    with open(path) as handle:
        lines = handle.read().splitlines()
    header = lines[0].split(",")
    return [dict(zip(header, line.split(","))) for line in lines[1:] if line]


def write_rows(rows, out):
    if not rows:
        return
    header = list(rows[0])
    out.write(",".join(header) + "\n")
    for row in rows:
        out.write(",".join(row[h] for h in header) + "\n")


def transform(rows):
    return [{**row, "city": row["city"].upper()} for row in rows]


if __name__ == "__main__":
    write_rows(transform(read_rows(sys.argv[1])), sys.stdout)
