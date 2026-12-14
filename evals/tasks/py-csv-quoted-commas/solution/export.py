"""Reads customers and writes them back out with an upper-cased city column."""
import csv
import sys


def read_rows(path):
    with open(path, newline="") as handle:
        return list(csv.DictReader(handle))


def write_rows(rows, out):
    if not rows:
        return
    writer = csv.DictWriter(out, fieldnames=list(rows[0]), lineterminator="\n")
    writer.writeheader()
    writer.writerows(rows)


def transform(rows):
    return [{**row, "city": row["city"].upper()} for row in rows]


if __name__ == "__main__":
    write_rows(transform(read_rows(sys.argv[1])), sys.stdout)
