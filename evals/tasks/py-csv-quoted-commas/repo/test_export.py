import io
import unittest

from export import transform, write_rows


class ExportTest(unittest.TestCase):
    def test_transform(self):
        self.assertEqual(transform([{"city": "york"}]), [{"city": "YORK"}])

    def test_write(self):
        out = io.StringIO()
        write_rows([{"id": "1", "city": "X"}], out)
        self.assertEqual(out.getvalue().splitlines(), ["id,city", "1,X"])


if __name__ == "__main__":
    unittest.main()
