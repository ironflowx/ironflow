"""The crash test's function, for examples/executor.py: three steps, each appending
"<tag> <position>" to $CRASH_WORK, outside the engine, as its work, and "<tag> <position> told" once
the engine has told the code the step's outcome. The parent counts what really ran, and what was
acknowledged."""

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
        with open(os.environ["CRASH_WORK"], "a") as f:
            f.write(f"{value['tag']} {position} told\n")
    return {**value, "done": True}
