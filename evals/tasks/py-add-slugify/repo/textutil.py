"""Text helpers."""


def title_case(text):
    return " ".join(word.capitalize() for word in text.split())


def truncate(text, limit):
    if len(text) <= limit:
        return text
    return text[: max(limit - 1, 0)] + "…"
