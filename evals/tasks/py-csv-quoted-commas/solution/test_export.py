import io
import unittest

from export import read_rows, transform, write_rows


class ExportTest(unittest.TestCase):
    def test_transform(self):
        self.assertEqual(transform([{"city": "york"}]), [{"city": "YORK"}])

    def test_write(self):
        out = io.StringIO()
        write_rows([{"id": "1", "city": "X"}], out)
        self.assertEqual(out.getvalue().splitlines(), ["id,city", "1,X"])

    def test_quoted_comma(self):
        rows = read_rows("customers.csv")
        self.assertEqual(rows[1]["name"], "Smith, Jane")
