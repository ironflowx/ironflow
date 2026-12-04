"""The crash test's function, for examples/executor.py: three steps, each appending "<tag> <position>"
to $CRASH_WORK, outside the engine, as its work. The parent counts what really ran."""

import os


def work(tag, position):
    def step():
        with open(os.environ["CRASH_WORK"], "a") as f:
            f.write(f"{tag} {position}\n")
        return {"step": position}

    return step


def main(value, step):
    for position, name in enumerate(["reserve", "pay", "notify"], 1):
        step(name, work(value["tag"], position))
    return {**value, "done": True}
