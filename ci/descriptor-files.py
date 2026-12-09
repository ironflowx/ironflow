"""Print the name of each file in an encoded FileDescriptorSet, one a line, in its order.

Usage: descriptor-files.py <set>

ci/verify-release-archive.sh compares the names with the .proto files a release archive ships.
It reads only what it needs of the encoding: FileDescriptorSet.file is field 1, and
FileDescriptorProto.name is field 1 of each.
"""

import sys


def fields(data):
    """Each field of a message as (number, value): bytes for a length-delimited one, else None."""
    at = 0
    while at < len(data):
        key, at = varint(data, at)
        number, wire = key >> 3, key & 7
        if wire == 0:
            _, at = varint(data, at)
            value = None
        elif wire == 1:
            at, value = at + 8, None
        elif wire == 5:
            at, value = at + 4, None
        elif wire == 2:
            length, at = varint(data, at)
            value = data[at : at + length]
            at += length
        else:
            raise ValueError(f"wire type {wire}")
        if at > len(data):
            raise ValueError("a field runs past the end")
        yield number, value


def varint(data, at):
    value = shift = 0
    while True:
        if at >= len(data) or shift > 63:
            raise ValueError("a varint runs past the end")
        byte = data[at]
        at += 1
        value |= (byte & 0x7F) << shift
        shift += 7
        if not byte & 0x80:
            return value, at


def main():
    with open(sys.argv[1], "rb") as f:
        data = f.read()
    try:
        for number, file in fields(data):
            if number == 1 and file is not None:
                names = [value for field, value in fields(file) if field == 1]
                print(names[0].decode())
    except (ValueError, IndexError, AttributeError) as e:
        sys.exit(f"not a FileDescriptorSet: {e}")


if __name__ == "__main__":
    main()
