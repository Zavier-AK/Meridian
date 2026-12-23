def dedupe(items):
    """Items with duplicates removed, keeping the first occurrence of each, in order."""
    seen = []
    out = []
    for item in items:
        if item not in seen:
            seen.append(item)
            out.append(item)
    return out
