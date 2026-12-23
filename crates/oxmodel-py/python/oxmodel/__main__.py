"""The `oxmodel` command."""

from __future__ import annotations

import sys

from oxmodel._oxmodel import run_cli


def main() -> None:
    sys.exit(run_cli(["oxmodel", *sys.argv[1:]]))


if __name__ == "__main__":
    main()
