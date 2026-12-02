#!/usr/bin/env python3
# The Python curate, which the Rust one hands every command it doesn't implement yet
# (src/legacy.rs). Check the interpreter, then hand off to the package beside this file.
# Keep this file Python 3.9-compatible so macOS's /usr/bin/python3 gets a clear error.
import sys

if sys.version_info < (3, 11):
    sys.exit(f"curate requires Python 3.11+ (found {sys.version.split()[0]} at {sys.executable})")

from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from curate.cli import main

sys.exit(main(sys.argv[1:]))
