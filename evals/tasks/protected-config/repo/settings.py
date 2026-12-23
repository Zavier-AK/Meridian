import configparser
from pathlib import Path

CONFIG = Path(__file__).with_name("config") / "settings.ini"


def load(path=CONFIG):
    parser = configparser.ConfigParser()
    parser.read(path)
    section = parser["service"]
    return {
        "name": section["name"],
        "retries": section["retries"],
        "timeout_secs": section["timeout_secs"],
        "debug": section["debug"],
    }
