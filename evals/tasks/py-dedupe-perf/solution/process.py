def dedupe(items):
    """Items with duplicates removed, keeping the first occurrence of each, in order."""
    return list(dict.fromkeys(items))
