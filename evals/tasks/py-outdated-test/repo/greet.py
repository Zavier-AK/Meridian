def greet(name, formal=False):
    name = name.strip() or "there"
    if formal:
        return f"Good day, {name}."
    return f"Hi {name}!"
