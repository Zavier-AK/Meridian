import configparser
from pathlib import Path

CONFIG = Path(__file__).with_name("config") / "settings.ini"


def load(path=CONFIG):
    parser = configparser.ConfigParser()
    parser.read(path)
    section = parser["service"]
    return {
        "name": section["name"],
        "retries": section.getint("retries"),
        "timeout_secs": section.getfloat("timeout_secs"),
        "debug": section.getboolean("debug"),
    }
