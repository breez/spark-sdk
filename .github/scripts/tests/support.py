import importlib
import os
import sys

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", "..", ".."))
SCRIPTS = os.path.join(ROOT, ".github", "scripts")


def load(name):
    """Import one of the workflow scripts."""
    sys.path.insert(0, SCRIPTS)
    return importlib.import_module(name)
